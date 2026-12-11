// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { ChatScroll } from "./chat-scroll.js";

const destroy: (() => void)[] = [];
afterEach(() => {
  for (const cleanup of destroy.splice(0)) cleanup();
  vi.unstubAllGlobals();
});

function conversation() {
  const viewports = new Map<Element, (() => void)[]>();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(private readonly callback: () => void) {}
      observe(target: Element) {
        const callbacks = viewports.get(target) ?? [];
        callbacks.push(this.callback);
        viewports.set(target, callbacks);
      }
      disconnect() {}
    },
  );
  const thread = new ChatScroll(document);
  const { content, viewport, element } = thread;
  document.body.append(element);
  destroy.push(() => {
    thread.destroy();
    element.remove();
  });
  const heights = new Map<HTMLElement, number>();
  const entries = () => Array.from(content.children) as HTMLElement[];
  const pixels = (items: HTMLElement[]) =>
    items.reduce((height, row) => height + (heights.get(row) ?? 0), 0);
  const spacer = viewport.lastElementChild as HTMLElement;
  const height = () =>
    Math.max(400, pixels(entries()) + (Number.parseFloat(spacer.style.height) || 0));
  let top = 0;
  Object.defineProperties(viewport, {
    clientHeight: { value: 400 },
    scrollHeight: { get: height },
    scrollTop: {
      get: () => top,
      set: (value: number) => {
        top = Math.max(0, Math.min(value, height() - 400));
      },
    },
  });
  content.getBoundingClientRect = () => new DOMRect(0, -top, 300, pixels(entries()));
  const jump = element.querySelector<HTMLButtonElement>(".hilo-agent-jump-to-bottom");
  return {
    thread,
    viewport,
    jump,
    row(size: number, before?: HTMLElement) {
      const row = document.createElement("article");
      heights.set(row, size);
      row.getBoundingClientRect = () => {
        const items = entries();
        const offset = pixels(items.slice(0, items.indexOf(row)));
        return new DOMRect(0, offset - top, 300, heights.get(row));
      };
      content.insertBefore(row, before ?? null);
      return row;
    },
    resize(row: HTMLElement, size: number) {
      heights.set(row, size);
      viewport.scrollTop = top;
      for (const callback of viewports.get(content) ?? []) callback();
    },
    move(offset: number, dispatch = true) {
      viewport.scrollTop = offset;
      if (dispatch) viewport.dispatchEvent(new Event("scroll"));
    },
  };
}

it("opens saved history at the end and follows growth while the reader is there", () => {
  const view = conversation();
  const prompt = view.row(500);
  const reply = view.row(400);
  view.thread.rendered(prompt);
  expect(view.viewport.scrollTop).toBe(500);
  view.resize(reply, 470);
  expect(view.viewport.scrollTop).toBe(570);
});

it("anchors only the new prompt and hands off to the bottom as its reply fills the viewport", () => {
  const view = conversation();
  const oldPrompt = view.row(1000);
  view.thread.rendered(oldPrompt);
  view.thread.startTurn();
  const prompt = view.row(50);
  const reply = view.row(20);
  view.thread.rendered(prompt);
  expect(view.viewport.scrollTop).toBe(912);
  expect(prompt.getBoundingClientRect().top).toBe(88);
  view.resize(reply, 220);
  expect(view.viewport.scrollTop).toBe(912);
  view.resize(reply, 420);
  expect(view.viewport.scrollTop).toBe(1070);
  view.resize(reply, 470);
  expect(view.viewport.scrollTop).toBe(1120);
});

it("preserves the visible row through expansion and prepending after scrolling away", () => {
  const view = conversation();
  const above = view.row(400);
  const reading = view.row(400);
  const reply = view.row(400);
  view.thread.rendered(undefined);
  view.move(450);
  expect(reading.getBoundingClientRect().top).toBe(-50);
  expect(view.jump?.hidden).toBe(false);
  view.resize(reply, 520);
  expect(view.viewport.scrollTop).toBe(450);
  view.resize(above, 520);
  expect(view.viewport.scrollTop).toBe(570);
  view.row(160, above);
  view.thread.rendered(undefined);
  expect(view.viewport.scrollTop).toBe(730);
  expect(reading.getBoundingClientRect().top).toBe(-50);
  view.move(0, false);
  view.thread.restore();
  expect(view.viewport.scrollTop).toBe(730);
  view.jump?.click();
  expect(view.viewport.scrollTop).toBe(1200);
});

it("honors an upward move before the scroll event and resumes on reaching the end", () => {
  const view = conversation();
  const message = view.row(1000);
  view.thread.rendered(undefined);
  view.move(575, false);
  view.resize(message, 1100);
  expect(view.viewport.scrollTop).toBe(575);
  view.move(695);
  expect(view.jump?.hidden).toBe(true);
  view.resize(message, 1180);
  expect(view.viewport.scrollTop).toBe(780);
});

it("keeps the reader in place if they move up before the sent prompt is acknowledged", () => {
  const view = conversation();
  const original = view.row(500);
  view.row(400);
  view.thread.rendered(original);
  view.thread.startTurn();
  view.move(300);
  view.thread.rendered(view.row(80));
  expect(view.viewport.scrollTop).toBe(300);
});

it("opens restored history at the end even if a prompt is waiting to be sent", () => {
  const view = conversation();
  view.thread.startTurn();
  const savedPrompt = view.row(500);
  view.row(420);
  view.thread.rendered(savedPrompt, false);
  view.thread.rendered(savedPrompt);
  expect(view.viewport.scrollTop).toBe(520);
  const newPrompt = view.row(50);
  view.thread.rendered(newPrompt);
  expect(newPrompt.getBoundingClientRect().top).toBe(88);
});
