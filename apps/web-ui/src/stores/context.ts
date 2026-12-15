import type { AtomicStore } from "../state/atomic-store.js";
import type { WorkspaceNavigationState } from "../state/workspace-navigation.js";
import type { DocumentBuffers } from "./documents.js";
import type {
  ActivityState,
  CockpitStoreBundle,
  InspectorState,
  SessionsState,
  SidebarState,
} from "./types.js";

/** What every group of store actions works on. */
export interface StoreContext {
  readonly activityStore: AtomicStore<ActivityState>;
  readonly sidebarStore: AtomicStore<SidebarState>;
  readonly sessionsStore: AtomicStore<SessionsState>;
  readonly inspectorStore: AtomicStore<InspectorState>;
  readonly navigation: AtomicStore<WorkspaceNavigationState>;
  /** In-memory text of every document the cockpit has shown, by relative path. */
  readonly documents: DocumentBuffers;
  /** The assembled bundle, for actions that call actions of another group. */
  readonly bundle: () => CockpitStoreBundle;
}
