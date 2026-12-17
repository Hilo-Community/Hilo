// @vitest-environment happy-dom
import { promptInputOf } from "@hilo/editor-cm6";
import { describe, expect, it, vi } from "vitest";
import { NativeChatPane } from "../../../src/cockpit/panels/native-chat-pane.js";
import { createCockpitStoreBundle } from "../../../src/stores/index.js";

function deferred() {
  let resolve!: (value: string) => void;
  const promise = new Promise<string>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
function mount(
  send: (id: string, history: readonly { role: string; content: string }[]) => Promise<string>,
) {
  const stores = createCockpitStoreBundle();
  const id = stores.sessionsStore.getState().activeChatId;
  const cancel = vi.fn(async () => undefined);
  const pane = new NativeChatPane(
    document,
    stores,
    id,
    { send, cancel },
    () => [],
    () => {},
  );
  document.body.append(pane.wrapper);
  const submit = (text: string) => {
    promptInputOf(pane.wrapper.querySelector(".cm-editor"))?.setText(text);
    pane.wrapper.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
  };
  return {
    pane,
    cancel,
    submit,
    messages: () => stores.sessionsStore.getState().messagesByChatId[id],
  };
}

describe("native request lifecycle", () => {
  it("ignores a cancelled reply after the next turn has completed", async () => {
    const first = deferred();
    const send = vi.fn().mockReturnValueOnce(first.promise).mockResolvedValueOnce("current reply");
    const s = mount(send);
    s.submit("first");
    const firstId = send.mock.calls[0]?.[0];
    s.pane.cancel();
    expect(s.cancel).toHaveBeenCalledExactlyOnceWith(firstId);
    s.submit("second");
    await vi.waitFor(() => expect(s.messages()).toHaveLength(3));
    first.resolve("obsolete reply");
    await first.promise;
    expect(s.messages()?.map((m) => m.content)).toEqual(["first", "second", "current reply"]);
    expect(s.pane.requestId).toBeUndefined();
    s.pane.destroy();
    s.pane.wrapper.remove();
  });

  it("cancels on destruction and does not recreate a removed thread from a late reply", async () => {
    const reply = deferred();
    const send = vi.fn(() => reply.promise);
    const s = mount(send);
    s.submit("hello");
    const messages = s.messages();
    s.pane.destroy();
    s.pane.wrapper.remove();
    reply.resolve("too late");
    await reply.promise;
    expect(s.cancel).toHaveBeenCalledOnce();
    expect(s.messages()).toBe(messages);
  });
});
