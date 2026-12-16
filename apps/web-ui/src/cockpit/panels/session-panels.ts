import { AgentPanel } from "../../agent/panel.js";
import type { AgentHost, AgentState } from "../../agent/store.js";
import type { FileChange } from "../../agent/views/changes-view.js";
import type { CockpitChatTab, CockpitStoreBundle } from "../../stores/index.js";
import { type AgentBadgeInputs, nextAgentBadge } from "../../stores/session-status.js";
import type { NativeChatHost } from "../../ui/chat-composer.js";
import {
  type TerminalHost,
  TerminalPane,
  type TerminalViewFactory,
} from "../terminal/terminal-pane.js";
import { NativeChatPane } from "./native-chat-pane.js";

/** Host capabilities for a terminal session, independent of its layout. */
export interface SessionTerminalServices {
  readonly host: TerminalHost;
  readonly createView: TerminalViewFactory;
}

/** ACP host and navigation actions needed to compose an agent panel. */
export interface AgentPanelServices {
  readonly host: AgentHost;
  openLocation(path: string, line: number): Promise<void>;
  openReview?(chatId: string, changes: readonly FileChange[]): boolean;
  hasPendingReview?(chatId: string, changes: readonly FileChange[]): boolean;
}

/** The part of an agent panel's state its sidebar/tab badge follows. */
function badgeInputs(state: AgentState): AgentBadgeInputs {
  return {
    busy: state.busy,
    pendingPermissions: state.permissions.length,
    error: state.error,
  };
}

/** Session lifetime is independent of group selection, visibility and layout containers. */
export class SessionPanels {
  readonly terminalsById = new Map<string, TerminalPane>();
  readonly agentsById = new Map<string, AgentPanel>();
  readonly nativeById = new Map<string, NativeChatPane>();
  private readonly restoredChats: Set<string>;
  private readonly subscriptions = new Map<string, () => void>();
  private readonly stopNativeStatusChanges: (() => void) | undefined;

  constructor(
    private readonly doc: Document,
    private readonly stores: CockpitStoreBundle,
    private readonly terminals: SessionTerminalServices | null,
    private readonly agents: AgentPanelServices | null,
    private readonly nativeChat: NativeChatHost | undefined,
    private readonly settings: { select(): void; selectAgents?(): void } | undefined,
    private readonly startTurn: (chatId: string) => void,
  ) {
    this.restoredChats = new Set(
      stores.sessionsStore
        .getState()
        .chats.filter((chat) => chat.kind === "agent" && chat.agentId)
        .map((chat) => chat.chatId),
    );
    this.stopNativeStatusChanges = nativeChat?.onStatusChanged?.(() => {
      for (const pane of this.nativeById.values()) pane.clearIdleStatus();
    });
  }

  reconcile(chats: readonly CockpitChatTab[]): void {
    // Use all sessions, including hidden panels and inactive groups. Visibility does not
    // end a request or discard the composer's draft; only removing the session does.
    const chatsById = new Map(chats.map((chat) => [chat.chatId, chat]));
    for (const id of this.nativeById.keys()) {
      if (!chatsById.has(id)) this.removeNativePane(id);
    }
    for (const id of this.restoredChats) {
      if (chatsById.has(id)) continue;
      this.restoredChats.delete(id);
      if (!this.agentsById.has(id))
        void this.agents?.host.transcripts?.remove(id).catch(() => undefined);
    }
    for (const [id, pane] of this.agentsById) {
      if (!chatsById.has(id)) {
        // The session was closed: its saved conversation goes with it.
        this.subscriptions.get(id)?.();
        this.subscriptions.delete(id);
        pane.discard();
        pane.destroy();
        this.agentsById.delete(id);
      }
    }
    for (const [id, pane] of this.terminalsById) {
      if (!chatsById.has(id)) {
        pane.destroy();
        this.terminalsById.delete(id);
      }
    }
  }

  destroy(): void {
    this.stopNativeStatusChanges?.();
    for (const stop of this.subscriptions.values()) stop();
    this.subscriptions.clear();
    for (const pane of this.terminalsById.values()) pane.destroy();
    this.terminalsById.clear();
    for (const pane of this.agentsById.values()) pane.destroy();
    this.agentsById.clear();
    for (const id of this.nativeById.keys()) this.removeNativePane(id);
  }

  ensureTerminal(chat: CockpitChatTab): TerminalPane | undefined {
    if (!this.terminals) return undefined;
    let pane = this.terminalsById.get(chat.chatId);
    if (!pane) {
      pane = new TerminalPane(
        this.doc,
        this.terminals.host,
        this.terminals.createView,
        (running) => this.stores.setTerminalRunning(chat.chatId, running),
        (status) =>
          this.stores.setTerminalAgentStatus(
            chat.chatId,
            status.agentId,
            status.busy,
            status.title,
          ),
      );
      this.terminalsById.set(chat.chatId, pane);
    }
    return pane;
  }

  ensureAgent(chat: CockpitChatTab): AgentPanel {
    if (!this.agents || chat.kind !== "agent" || !chat.agentId)
      throw new Error("ACP agent host is unavailable");
    let pane = this.agentsById.get(chat.chatId);
    if (!pane) {
      const cwd = chat.cwd ?? this.stores.navigation.getState().projectPath;
      pane = new AgentPanel(this.doc, {
        host: this.agents.host,
        openLocation: this.agents.openLocation,
        identity: { agentId: chat.agentId, name: chat.agentName ?? chat.title },
        autoStart: !this.restoredChats.has(chat.chatId),
        history: {
          chatId: chat.chatId,
          restore: this.restoredChats.has(chat.chatId),
          ...(cwd ? { cwd } : {}),
        },
        mentionPaths: (query) => this.mentionPaths(cwd, query),
        openReview: (changes) => this.agents?.openReview?.(chat.chatId, changes) ?? false,
        hasPendingReview: (changes) =>
          this.agents?.hasPendingReview?.(chat.chatId, changes) ?? false,
      });
      this.agentsById.set(chat.chatId, pane);
      this.subscriptions.set(
        chat.chatId,
        pane.store.subscribe((state, prevState) => {
          // The agent named its session: that name becomes the panel's and the sidebar's.
          if (state.sessionTitle && state.sessionTitle !== prevState.sessionTitle)
            this.stores.applyAgentTitle(chat.chatId, state.sessionTitle);
          const tab = this.stores.sessionsStore
            .getState()
            .chats.find((c) => c.chatId === chat.chatId);
          const current = tab?.kind === "agent" ? tab.statusBadge : undefined;
          const badge = nextAgentBadge(badgeInputs(prevState), badgeInputs(state), current);
          if (badge !== current) this.stores.setChatStatusBadge(chat.chatId, badge);
        }),
      );
    }
    return pane;
  }

  /** Reuse the composer and its in-flight request for the entire session lifetime. */
  ensureNative(chatId: string): NativeChatPane {
    const existing = this.nativeById.get(chatId);
    if (existing) return existing;
    const host = this.nativeChat;
    if (!host) throw new Error("Native chat host is unavailable");
    const settings = this.settings;
    const pane = new NativeChatPane(
      this.doc,
      this.stores,
      chatId,
      host,
      (query) => this.mentionPaths(this.stores.navigation.getState().projectPath, query),
      () => this.startTurn(chatId),
      settings
        ? () => {
            if (settings.selectAgents) settings.selectAgents();
            else settings.select();
          }
        : undefined,
    );
    this.nativeById.set(chatId, pane);
    return pane;
  }

  removeNativePane(chatId: string): void {
    this.nativeById.get(chatId)?.destroy();
    this.nativeById.delete(chatId);
  }

  private mentionPaths(cwd: string, query: string): readonly string[] {
    if (cwd !== this.stores.navigation.getState().projectPath) return [];
    const needle = query.toLowerCase();
    const matches: string[] = [];
    for (const file of this.stores.sidebarStore.getState().fileTree) {
      if (!file.isDirectory && file.path.toLowerCase().includes(needle)) {
        matches.push(file.path);
        if (matches.length === 12) break;
      }
    }
    return matches;
  }
}
