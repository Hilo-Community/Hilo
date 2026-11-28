// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { createCockpitStoreBundle } from "../stores/index.js";
import { attachMarquee } from "../ui/marquee.js";
import { AgentStore } from "./store.js";

describe("the title an agent gives its session", () => {
  it("is taken from ACP session_info_update, as one line", () => {
    const store = new AgentStore((callback) => callback());
    store.enqueue({
      type: "update",
      update: {
        sessionUpdate: "session_info_update",
        title: "  Mensajes ACP\\n hasta Hilo ".replace("\\n", "\n"),
      },
    });
    expect(store.getState().sessionTitle).toBe("Mensajes ACP hasta Hilo");
  });

  it("names the session in the header and the sidebar, but never over the user's own name", () => {
    const stores = createCockpitStoreBundle();
    const id = stores.createChat({ agentId: "claude-acp", agentName: "Claude Agent" });
    if (!id) throw new Error("no chat");
    const title = () => stores.zone3.getState().chats.find((chat) => chat.chatId === id)?.title;
    // Default name ("Claude Agent"): the agent's title replaces it. The panel header and the
    // sidebar both read the session's title from here.
    stores.applyAgentTitle(id, "Mensajes ACP hasta Hilo");
    expect(title()).toBe("Mensajes ACP hasta Hilo");
    // The agent refines its title: it follows.
    stores.applyAgentTitle(id, "Flujo de mensajes ACP");
    expect(title()).toBe("Flujo de mensajes ACP");
    // The user renames it: the agent no longer changes it.
    stores.renameChat(id, "Mi chat");
    stores.applyAgentTitle(id, "Otro título");
    expect(title()).toBe("Mi chat");
  });
});

describe("a label longer than its room", () => {
  it("fades its cut edge, and stops fading once it fits", () => {
    const label = document.createElement("span");
    let width = 300;
    Object.defineProperty(label, "scrollWidth", { get: () => width });
    Object.defineProperty(label, "clientWidth", { get: () => 120 });
    const marquee = attachMarquee(label);
    expect(label.classList.contains("hilo-marquee")).toBe(true);
    expect(label.dataset.overflow).toBe("end");
    // Scrolled to its end: the fade moves to the start.
    Object.defineProperty(label, "scrollLeft", { value: 180, writable: true });
    marquee.update();
    label.scrollLeft = 180;
    label.dispatchEvent(new Event("pointerleave"));
    width = 100;
    marquee.update();
    expect(label.dataset.overflow).toBeUndefined();
    marquee.destroy();
    expect(label.classList.contains("hilo-marquee")).toBe(false);
  });
});
