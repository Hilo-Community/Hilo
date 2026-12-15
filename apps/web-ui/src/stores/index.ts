import { createWorkspaceNavigation } from "../state/workspace-navigation.js";
import { createActivityActions } from "./activity-actions.js";
import { createAgentQueueActions } from "./agent-queue.js";
import { createChatActions } from "./chat-actions.js";
import type { StoreContext } from "./context.js";
import { createDocumentActions } from "./documents.js";
import { createExplorerActions } from "./explorer-actions.js";
import { createInitialStores } from "./initial-state.js";
import { createSearchActions } from "./search.js";
import { createSessionStatusActions } from "./session-status.js";
import type { CockpitStoreBundle, CockpitStoreOptions } from "./types.js";

export {
  extractSymbolsHeuristically as extractAstSymbolsFromSource,
  inferImpactedTestsHeuristically as computeImpactedTestsForBuffer,
} from "../analysis/cockpit-analysis.js";
export { AtomicStore, type StoreListener } from "../state/atomic-store.js";
export * from "../state/ui-preferences.js";
export { HILO_DESIGN_TOKENS, type DesignStateTokens } from "../theme/design-state-tokens.js";
export type { AreaSize } from "../layout/layout-tree.js";
export type { WorkGroup, WorkspaceNavigationState } from "../state/workspace-navigation.js";
export { resolveGroupLayout, resolveGroupMaximized } from "../state/workspace-navigation.js";
export type * from "./types.js";

/**
 * The cockpit state: one atomic store per responsibility plus the actions that change them, grouped by
 * concern (activity bar, sessions, documents, explorer, search, agent queue, navigation).
 */
export function createCockpitStoreBundle(options?: CockpitStoreOptions): CockpitStoreBundle {
  const { activityStore, sidebarStore, sessionsStore, inspectorStore, documents, initialChats } =
    createInitialStores(options);

  const navigationActions = createWorkspaceNavigation(
    options?.initialNavigation,
    initialChats.map((chat) => chat.chatId),
    () =>
      sessionsStore
        .getState()
        .chats.flatMap((chat) => (chat.kind === "agent" && chat.panelHidden ? [] : [chat.chatId])),
    (chatId) => bundle.selectChat(chatId),
  );

  const ctx: StoreContext = {
    activityStore,
    sidebarStore,
    sessionsStore,
    inspectorStore,
    navigation: navigationActions.navigation,
    documents,
    bundle: () => bundle,
  };

  const bundle: CockpitStoreBundle = {
    ...navigationActions,
    zone1: activityStore,
    zone2: sidebarStore,
    zone3: sessionsStore,
    zone4: inspectorStore,
    activityStore,
    sidebarStore,
    sessionsStore,
    inspectorStore,
    ...createActivityActions(ctx),
    ...createChatActions(ctx, options?.followChatDocuments ?? true),
    ...createDocumentActions(ctx),
    ...createExplorerActions(ctx),
    ...createSearchActions(ctx),
    ...createAgentQueueActions(ctx),
    ...createSessionStatusActions(ctx),
  };
  return bundle;
}
