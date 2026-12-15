import { isAcpContextTitle } from "../agent/session-title.js";
import {
  type AreaSize,
  DEFAULT_LAYOUT_ASPECT,
  type SplitDirection,
  type SplitPosition,
  addPanel,
  placePanel,
} from "../layout/layout-tree.js";
import { resolveGroupLayout, resolveGroupMaximized } from "../state/workspace-navigation.js";
import type { StoreContext } from "./context.js";
import type { CockpitChatTab, CockpitStoreBundle, CreateChatOptions } from "./types.js";

type ChatActions = Pick<
  CockpitStoreBundle,
  | "createChat"
  | "canCreateChat"
  | "toggleMaximizeChat"
  | "showGroupTiled"
  | "setPanelArea"
  | "getPanelArea"
  | "renameChat"
  | "applyAgentTitle"
  | "selectChat"
  | "hideChatPanel"
  | "closeChat"
>;

/** Zone 3 sessions: creating them into a tab's layout, selecting (syncing Zone 4), renaming, closing. */
export function createChatActions(ctx: StoreContext, followChatDocuments: boolean): ChatActions {
  const { sidebarStore, sessionsStore, inspectorStore, navigation, documents } = ctx;
  let panelArea: AreaSize | null = null;

  /** Where and whether a new panel fits in a tab; null when it does not. */
  const planNewPanel = (options: CreateChatOptions | undefined, chatId: string) => {
    const state = navigation.getState();
    const group = state.groups.find(
      (item) => item.id === (options?.groupId ?? state.activeGroupId),
    );
    if (!group) return null;
    const hidden = new Set(
      sessionsStore
        .getState()
        .chats.flatMap((chat) => (chat.kind === "agent" && chat.panelHidden ? [chat.chatId] : [])),
    );
    const visibleIds = group.chatIds.filter((id) => !hidden.has(id));
    const current = hidden.size
      ? resolveGroupLayout({ ...group, chatIds: visibleIds })
      : resolveGroupLayout(group);
    const place = (placement: {
      target?: string;
      direction?: SplitDirection;
      position?: SplitPosition;
    }) =>
      // Without a measured area (not laid out yet) any placement is accepted.
      panelArea
        ? placePanel(current, chatId, panelArea, placement)
        : addPanel(current, chatId, { ...placement, aspect: DEFAULT_LAYOUT_ASPECT });
    const active = sessionsStore.getState().activeChatId;
    const anchor = visibleIds.includes(active) ? active : group.lastActiveChatId;
    const inOrder =
      options?.nextToActive && !options.from && anchor && visibleIds.includes(anchor)
        ? place({ target: anchor, direction: "row", position: "after" })
        : null;
    const layout =
      inOrder ??
      place({
        ...(options?.from && visibleIds.includes(options.from) ? { target: options.from } : {}),
        ...(options?.direction ? { direction: options.direction } : {}),
        ...(options?.position ? { position: options.position } : {}),
      });
    if (!layout) return null;
    return { group, layout };
  };

  const nextChatId = () => {
    const taken = new Set(sessionsStore.getState().chats.map((chat) => chat.chatId));
    let n = taken.size + 1;
    while (taken.has(`chat-${n}`)) n += 1;
    return `chat-${n}`;
  };

  /**
   * Synchronize Zone 4 right inspector with the selected chat in Zone 3 in `< 10 ms`.
   */
  const selectChat = (chatId: string): number => {
    const t0 = performance.now();
    const chatState = sessionsStore.getState();
    const targetChat = chatState.chats.find((c) => c.chatId === chatId);
    if (!targetChat) {
      return 0;
    }

    const currentNavigation = navigation.getState();
    const group = currentNavigation.groups.find((group) => group.chatIds.includes(chatId));
    // While a session is shown alone, selecting another one (a header tab) shows that one.
    const maximizedFollows = !!group && resolveGroupMaximized(group) !== null;
    if (
      group &&
      (currentNavigation.activeGroupId !== group.id ||
        group.lastActiveChatId !== chatId ||
        (maximizedFollows && group.maximizedChatId !== chatId))
    ) {
      navigation.setState((prev) => ({
        ...prev,
        activeGroupId: group.id,
        groups: prev.groups.map((item) =>
          item.id === group.id
            ? {
                ...item,
                lastActiveChatId: chatId,
                ...(maximizedFollows ? { maximizedChatId: chatId } : {}),
              }
            : item,
        ),
      }));
    }
    if (
      chatState.activeChatId !== chatId ||
      (targetChat.kind === "agent" && targetChat.panelHidden)
    )
      sessionsStore.setState((prev) => ({
        ...prev,
        activeChatId: chatId,
        chats: prev.chats.map((chat) =>
          chat.chatId === chatId && chat.kind === "agent" && chat.panelHidden
            ? { ...chat, panelHidden: false }
            : chat,
        ),
      }));

    // Looking at the chat dismisses what it only had to report (a finished turn, an error, or a
    // terminal's finished-agent mark). A running turn or a pending permission is still current.
    if (
      targetChat.kind === "agent"
        ? targetChat.statusBadge === "done" || targetChat.statusBadge === "error"
        : targetChat.detectedAgentFinished === true
    ) {
      ctx.bundle().clearChatStatusBadge(chatId);
    }

    // A shell has no document or validation state: the inspector keeps what it shows.
    if (targetChat.kind === "terminal") return Math.max(0, performance.now() - t0);

    const syncDurationMs = Math.max(0, performance.now() - t0);
    if (!followChatDocuments) {
      inspectorStore.setState((prev) => ({
        ...prev,
        syncedChatId: chatId,
        lastSyncDurationMs: syncDurationMs,
      }));
      return syncDurationMs;
    }
    const nextDocId = targetChat.targetDocumentId ?? inspectorStore.getState().activeDocumentId;
    const bufRecord = documents.get(nextDocId);
    inspectorStore.setState((prev) => ({
      ...prev,
      syncedChatId: chatId,
      activeDocumentId: nextDocId,
      activeValidationState: bufRecord?.validationState ?? targetChat.validationState,
      previewUrl: targetChat.previewUrl ?? prev.previewUrl,
      lastSyncDurationMs: syncDurationMs,
      hasUnsavedChanges: bufRecord?.unsaved ?? false,
    }));

    return syncDurationMs;
  };

  const setMaximized = (groupId: string, chatId: string | null): void => {
    const group = navigation.getState().groups.find((item) => item.id === groupId);
    if (!group || (group.maximizedChatId ?? null) === chatId) return;
    navigation.setState((prev) => ({
      ...prev,
      groups: prev.groups.map((item) =>
        item.id === groupId ? { ...item, maximizedChatId: chatId } : item,
      ),
    }));
  };

  const showChatAlone = (chatId: string): void => {
    const group = navigation.getState().groups.find((item) => item.chatIds.includes(chatId));
    if (!group) return;
    setMaximized(group.id, chatId);
    // The session shown alone is the selected one (Zone 4 follows it).
    selectChat(chatId);
  };

  return {
    setPanelArea(area: AreaSize | null): void {
      panelArea = area && area.widthPx > 0 && area.heightPx > 0 ? area : null;
    },

    getPanelArea(): AreaSize | null {
      return panelArea;
    },

    toggleMaximizeChat(chatId: string): void {
      const group = navigation.getState().groups.find((item) => item.chatIds.includes(chatId));
      if (!group) return;
      if (resolveGroupMaximized(group) === chatId) setMaximized(group.id, null);
      else showChatAlone(chatId);
    },

    showGroupTiled(groupId: string): void {
      setMaximized(groupId, null);
    },

    canCreateChat(options?: CreateChatOptions): boolean {
      return planNewPanel(options, "\u0000candidate") !== null;
    },

    createChat(options?: CreateChatOptions): string | null {
      const z3 = sessionsStore.getState();
      const neighbour = z3.chats.find((chat) => chat.chatId === (options?.from ?? z3.activeChatId));
      // A new session takes the model of the one next to it, but a shell has no model to share.
      const sibling = neighbour?.kind === "terminal" ? undefined : neighbour;
      const kind = options?.kind ?? "agent";
      const agentId = options?.native ? undefined : (options?.agentId ?? sibling?.agentId);
      const chatId = kind === "agent" && agentId ? crypto.randomUUID() : nextChatId();
      const plan = planNewPanel(options, chatId);
      if (!plan) return null;
      const agentName =
        options?.agentName ??
        sibling?.agentName ??
        options?.modelName ??
        sibling?.modelName ??
        "Codex";
      const createdAt = Date.now();
      const cwd = navigation.getState().projectPath;
      const chat: CockpitChatTab =
        kind === "terminal"
          ? {
              chatId,
              kind,
              title:
                options?.title?.trim() ||
                `Terminal${z3.chats.filter((item) => item.kind === "terminal").length > 0 ? ` ${z3.chats.filter((item) => item.kind === "terminal").length + 1}` : ""}`,
              validationState: "UnchangedBlue",
              lastActiveAt: Date.now(),
            }
          : {
              chatId,
              kind: "agent",
              ...(agentId ? { agentId, agentName } : {}),
              title:
                options?.title?.trim() ||
                options?.agentName ||
                sibling?.agentName ||
                `#${z3.chats.length + 1} New session`,
              modelName: options?.modelName ?? sibling?.modelName ?? "Codex",
              validationState: "UnchangedBlue",
              agentExecutionStatus: "Idle",
              createdAt,
              ...(cwd ? { cwd } : {}),
              lastActiveAt: createdAt,
            };
      sessionsStore.setState((prev) => ({
        ...prev,
        chats: [...prev.chats, chat],
        messagesByChatId: { ...prev.messagesByChatId, [chatId]: [] },
        terminalLogsByChatId: { ...prev.terminalLogsByChatId, [chatId]: [] },
      }));
      // The sidebar lists agent sessions; a shell is only a panel.
      if (chat.kind === "agent") {
        sidebarStore.setState((prev) => ({
          ...prev,
          sessions: [
            ...prev.sessions,
            {
              kind: "agent" as const,
              chatId,
              title: chat.title,
              modelName: chat.modelName,
              validationState: chat.validationState,
              targetDocumentId: inspectorStore.getState().activeDocumentId,
            },
          ],
        }));
      }
      navigation.setState((prev) => ({
        ...prev,
        groups: prev.groups.map((group) =>
          group.id === plan.group.id
            ? {
                ...group,
                chatIds: [...group.chatIds, chatId],
                layout: plan.layout,
                // A new panel is only seen in the tiled layout.
                maximizedChatId: null,
              }
            : group,
        ),
      }));
      selectChat(chatId);
      return chatId;
    },

    renameChat(id: string, title: string): void {
      const trimmed = title.trim();
      if (
        !trimmed ||
        !sessionsStore.getState().chats.some((chat) => chat.chatId === id && chat.title !== trimmed)
      )
        return;
      sessionsStore.setState((prev) => ({
        ...prev,
        chats: prev.chats.map((chat) => (chat.chatId === id ? { ...chat, title: trimmed } : chat)),
      }));
      sidebarStore.setState((prev) => ({
        ...prev,
        sessions: prev.sessions.map((session) =>
          session.chatId === id ? { ...session, title: trimmed } : session,
        ),
      }));
    },

    applyAgentTitle(id: string, title: string): void {
      // One line, of a length a header can hold; anything else from the agent is not a title.
      const named = title.replace(/\s+/g, " ").trim().slice(0, 120);
      const chat = sessionsStore.getState().chats.find((item) => item.chatId === id);
      if (!named || isAcpContextTitle(named) || chat?.kind !== "agent") return;
      const untouched =
        chat.title === chat.agentTitle ||
        chat.title === chat.agentName ||
        /^#\d+ New session$/.test(chat.title);
      if (!untouched || (chat.title === named && chat.agentTitle === named)) return;
      sessionsStore.setState((prev) => ({
        ...prev,
        chats: prev.chats.map((item) =>
          item.chatId === id && item.kind === "agent"
            ? { ...item, title: named, agentTitle: named }
            : item,
        ),
      }));
      sidebarStore.setState((prev) => ({
        ...prev,
        sessions: prev.sessions.map((session) =>
          session.chatId === id ? { ...session, title: named } : session,
        ),
      }));
    },

    selectChat,

    hideChatPanel(chatId: string): void {
      const state = sessionsStore.getState();
      const chat = state.chats.find((item) => item.chatId === chatId);
      if (chat?.kind !== "agent" || chat.panelHidden) return;
      const group = navigation.getState().groups.find((item) => item.chatIds.includes(chatId));
      const nextId =
        state.activeChatId === chatId
          ? state.chats.find(
              (item) =>
                item.chatId !== chatId &&
                group?.chatIds.includes(item.chatId) &&
                (item.kind === "terminal" || !item.panelHidden),
            )?.chatId
          : state.activeChatId;
      sessionsStore.setState((prev) => ({
        ...prev,
        activeChatId: nextId ?? "",
        chats: prev.chats.map((item) => (item === chat ? { ...chat, panelHidden: true } : item)),
      }));
      if (group?.maximizedChatId === chatId) {
        setMaximized(group.id, nextId && group.chatIds.includes(nextId) ? nextId : null);
      }
      if (nextId && nextId !== state.activeChatId) selectChat(nextId);
    },

    closeChat(chatId: string): void {
      const z3 = sessionsStore.getState();
      if (!z3.chats.some((c) => c.chatId === chatId)) return;
      const nextChats = z3.chats.filter((c) => c.chatId !== chatId);
      const group = navigation.getState().groups.find((group) => group.chatIds.includes(chatId));
      const visibleChats = nextChats.filter(
        (chat) => chat.kind === "terminal" || !chat.panelHidden,
      );
      const nextActiveChat =
        z3.activeChatId === chatId
          ? (visibleChats.find((chat) => group?.chatIds.includes(chat.chatId)) ?? visibleChats[0])
          : undefined;

      sidebarStore.setState((prev) => ({
        ...prev,
        sessions: prev.sessions.filter((s) => s.chatId !== chatId),
      }));

      sessionsStore.setState((prev) => ({
        ...prev,
        chats: nextChats,
        activeChatId:
          prev.activeChatId === chatId ? (nextActiveChat?.chatId ?? "") : prev.activeChatId,
      }));

      navigation.setState((prev) => ({
        ...prev,
        groups: prev.groups.map((group) =>
          group.chatIds.includes(chatId)
            ? {
                ...group,
                chatIds: group.chatIds.filter((id) => id !== chatId),
                maximizedChatId: group.maximizedChatId === chatId ? null : group.maximizedChatId,
                lastActiveChatId:
                  group.lastActiveChatId === chatId
                    ? group.chatIds.find((id) => id !== chatId)
                    : group.lastActiveChatId,
              }
            : group,
        ),
      }));
      if (nextActiveChat) {
        selectChat(nextActiveChat.chatId);
      }
    },
  };
}
