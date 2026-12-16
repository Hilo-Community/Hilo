import { expect, it, vi } from "vitest";
import { createCockpitStoreBundle } from "../../src/stores/index.js";
import type {
  ActivityState,
  InspectorState,
  SessionsState,
  SidebarState,
  Zone1ActivityState,
  Zone2SidebarState,
  Zone3MultiChatState,
  Zone4InspectorState,
} from "../../src/stores/index.js";

it("keeps legacy public store names as the same instances and exports compatible state types", () => {
  const stores = createCockpitStoreBundle();
  const pairs = [
    [stores.activityStore, stores.zone1],
    [stores.sidebarStore, stores.zone2],
    [stores.sessionsStore, stores.zone3],
    [stores.inspectorStore, stores.zone4],
  ];
  for (const [functional, legacy] of pairs) expect(functional).toBe(legacy);
  const notified = vi.fn();
  const unsubscribe = stores.zone1.subscribe(notified);
  stores.toggleSidebar();
  expect(notified).toHaveBeenCalledOnce();
  unsubscribe();
  const legacy: [Zone1ActivityState, Zone2SidebarState, Zone3MultiChatState, Zone4InspectorState] =
    [
      stores.zone1.getState(),
      stores.zone2.getState(),
      stores.zone3.getState(),
      stores.zone4.getState(),
    ];
  const functional: [ActivityState, SidebarState, SessionsState, InspectorState] = legacy;
  expect(functional[2]).toBe(stores.sessionsStore.getState());
});
