import { expect, it } from "vitest";
import { createCockpitStoreBundle } from "../../src/stores/index.js";
import { restoreCachedSession } from "../../src/stores/session-cache.js";
const base = { chatId: "legacy", title: "My session", validationState: "UnchangedBlue" };
it("persists the installed agent identity and inherits it when splitting", () => {
  const stores = createCockpitStoreBundle();
  const id = stores.createChat({
    agentId: "claude-acp",
    agentName: "Claude Agent",
    modelName: "Claude Agent",
  });
  const chat = stores.sessionsStore.getState().chats.find((item) => item.chatId === id);
  const restored = restoreCachedSession(JSON.parse(JSON.stringify(chat)));
  expect(restored).toMatchObject({
    kind: "agent",
    agentId: "claude-acp",
    agentName: "Claude Agent",
    title: "Claude Agent",
  });
  const split = stores.createChat({ from: id as string });
  expect(stores.sessionsStore.getState().chats.find((item) => item.chatId === split)).toMatchObject(
    {
      agentId: "claude-acp",
      agentName: "Claude Agent",
    },
  );
});
it("normalizes legacy agents and shells, and strips model/execution state from terminals", () => {
  expect(restoreCachedSession({ ...base, modelName: "Codex" })).toMatchObject({
    kind: "agent",
    modelName: "Codex",
  });
  expect(restoreCachedSession({ ...base, modelName: "Shell" })).toEqual({
    ...base,
    kind: "terminal",
  });
  expect(
    restoreCachedSession({
      ...base,
      kind: "terminal",
      modelName: "Codex",
      agentExecutionStatus: "Running",
    }),
  ).toEqual({ ...base, kind: "terminal" });
  expect(() => restoreCachedSession({ ...base, kind: "unexpected" })).toThrow();
  expect(() => restoreCachedSession({ ...base, kind: "agent" })).toThrow();
});
it("creates explicit sessions, excludes terminals from the agent list and refuses terminal agent tasks", () => {
  const stores = createCockpitStoreBundle();
  const terminal = stores.createChat({ kind: "terminal" });
  const chat = stores.sessionsStore.getState().chats.find((c) => c.chatId === terminal);
  expect(chat).toMatchObject({ kind: "terminal" });
  expect(chat).not.toHaveProperty("modelName");
  expect(stores.sidebarStore.getState().sessions.some((c) => c.chatId === terminal)).toBe(false);
  expect(() => stores.startAgentTaskOnChat(terminal as string)).toThrow("Only agent sessions");
  const agent = stores.createChat();
  expect(stores.sessionsStore.getState().chats.find((c) => c.chatId === agent)).toMatchObject({
    kind: "agent",
    modelName: "Codex",
  });
});

it("keeps a session's last activity time and drops an invalid one", () => {
  const base = { chatId: "a", title: "A", validationState: "UnchangedBlue", kind: "terminal" };
  expect(restoreCachedSession({ ...base, lastActiveAt: 1_700_000_000_000 }).lastActiveAt).toBe(
    1_700_000_000_000,
  );
  expect(restoreCachedSession({ ...base, lastActiveAt: "yesterday" }).lastActiveAt).toBeUndefined();
});

it("keeps the creation date and workspace of saved chat threads", () => {
  expect(
    restoreCachedSession({
      chatId: "copilot-chat",
      title: "Copilot",
      kind: "agent",
      agentId: "github-copilot-cli",
      modelName: "Copilot",
      validationState: "UnchangedBlue",
      createdAt: 42,
      cwd: "/projects/a",
    }),
  ).toMatchObject({ createdAt: 42, cwd: "/projects/a" });
});

it("replaces cached ACP context titles and accepts a later title from the agent", () => {
  const context =
    "About the environment you run in (from the editor, not a request): - The working dir";
  const cached = {
    ...base,
    title: context,
    agentTitle: context,
    agentId: "github-copilot-cli",
    modelName: "Copilot",
  };
  const chat = restoreCachedSession(cached);
  expect(chat).toMatchObject({ title: "Copilot", agentName: "Copilot" });
  expect(restoreCachedSession({ ...cached, title: "Mi chat" }).title).toBe("Mi chat");

  const stores = createCockpitStoreBundle({ initialChats: [chat] });
  stores.applyAgentTitle(chat.chatId, context);
  expect(stores.sessionsStore.getState().chats[0]?.title).toBe("Copilot");
  stores.applyAgentTitle(chat.chatId, "Revisar el proyecto");
  expect(stores.sidebarStore.getState().sessions[0]?.title).toBe("Revisar el proyecto");
});
