// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { ChatScroll } from "../../src/ui/chat-scroll.js";

const destroy: (() => void)[] = [];
afterEach(() => {
  for (const cleanup of destroy.splice(0)) cleanup();
  vi.unstubAllGlobals();
});

function conversation(observeEnd = false) {
  let endChanged: ((entries: { isIntersecting: boolean }[]) => void) | undefined;
  const disconnectEnd = vi.fn();
  vi.stubGlobal(
    "IntersectionObserver",
    observeEnd
      ? class {
          constructor(callback: typeof endChanged) {
            endChanged = callback;
          }
          observe() {}
          disconnect = disconnectEnd;
        }
      : undefined,
  );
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
  let viewportHeight = 400;
  const height = () =>
    Math.max(viewportHeight, pixels(entries()) + 1 + (Number.parseFloat(spacer.style.height) || 0));
  let top = 0;
  Object.defineProperties(viewport, {
    clientHeight: { get: () => viewportHeight },
    scrollHeight: { get: height },
    scrollTop: {
      get: () => {
        // Browsers also clamp after the turn spacer or content shrinks.
        top = Math.max(0, Math.min(top, height() - viewportHeight));
        return top;
      },
      set: (value: number) => {
        top = Math.max(0, Math.min(value, height() - viewportHeight));
      },
    },
  });
  content.getBoundingClientRect = () => new DOMRect(0, -top, 300, pixels(entries()));
  const jump = element.querySelector<HTMLButtonElement>(".hilo-agent-jump-to-bottom");
  const notifyResize = () => {
    for (const callback of viewports.get(content) ?? []) callback();
  };
  return {
    thread,
    viewport,
    content,
    jump,
    notifyResize,
    intersectEnd(visible: boolean) {
      endChanged?.([{ isIntersecting: visible }]);
    },
    disconnectEnd,
    resizeViewport(size: number) {
      viewportHeight = size;
      viewport.scrollTop = top;
      for (const callback of viewports.get(viewport) ?? []) callback();
    },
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
    setHeight(row: HTMLElement, size: number) {
      heights.set(row, size);
      viewport.scrollTop = top;
    },
    resize(row: HTMLElement, size: number) {
      heights.set(row, size);
      viewport.scrollTop = top;
      notifyResize();
    },
    move(offset: number, dispatch = true) {
      viewport.scrollTop = offset;
      if (dispatch) viewport.dispatchEvent(new Event("scroll"));
    },
  };
}

it("keeps following growth when the end marker leaves view, but respects scrolling up", () => {
  const view = conversation(true);
  const reply = view.row(1000);
  view.thread.rendered(undefined);
  view.intersectEnd(true);
  view.intersectEnd(false);
  view.resize(reply, 1100);
  expect(view.viewport.scrollTop).toBe(700);
  view.move(400);
  // A queued observation must not pull the reader back down.
  view.intersectEnd(true);
  view.resize(reply, 1200);
  expect(view.viewport.scrollTop).toBe(400);
  view.move(800);
  view.intersectEnd(true);
  view.resize(reply, 1300);
  expect(view.viewport.scrollTop).toBe(900);
  view.thread.destroy();
  expect(view.disconnectEnd).toHaveBeenCalled();
});

it("does not resume following on a stale end observation after a partial downward scroll", () => {
  const view = conversation(true);
  const reply = view.row(1000);
  view.thread.rendered(undefined);
  view.move(300);
  view.intersectEnd(false);
  view.move(400);
  view.intersectEnd(true);
  view.resize(reply, 1100);
  expect(view.viewport.scrollTop).toBe(400);
});

it.each([false, true])(
  "resumes at the bottom before its intersection notification (scroll event: %s)",
  (dispatchScroll) => {
    const view = conversation(true);
    const reply = view.row(1000);
    view.thread.rendered(undefined);
    view.intersectEnd(true);
    view.move(300);
    view.intersectEnd(false);
    view.move(600, dispatchScroll);
    // The next words can arrive before IntersectionObserver reports the scroll.
    view.resize(reply, 1100);
    view.intersectEnd(true);
    expect(view.viewport.scrollTop).toBe(700);
    view.resize(reply, 1200);
    expect(view.viewport.scrollTop).toBe(800);
  },
);

it("keeps following when the composer changes the available conversation height", () => {
  const view = conversation(true);
  const reply = view.row(1000);
  view.thread.rendered(undefined);
  view.intersectEnd(true);
  view.resizeViewport(300);
  expect(view.viewport.scrollTop).toBe(700);
  view.resizeViewport(400);
  expect(view.viewport.scrollTop).toBe(600);
  view.resize(reply, 1100);
  expect(view.viewport.scrollTop).toBe(700);
});

it.each([false, true])(
  "keeps following through bottom rounding, but respects an upward wheel (scroll event: %s)",
  (dispatchScroll) => {
    const view = conversation(true);
    const reply = view.row(1000);
    view.thread.rendered(undefined);
    view.intersectEnd(true);
    // Layout/scrollHeight rounding can report a tiny upward move without user input.
    view.move(599.4);
    view.resize(reply, 1100);
    expect(view.viewport.scrollTop).toBe(700);
    view.viewport.dispatchEvent(new WheelEvent("wheel", { deltaY: -1 }));
    view.move(699.4, dispatchScroll);
    view.resize(reply, 1200);
    expect(view.viewport.scrollTop).toBe(699.4);
  },
);

it("opens saved history at the end and follows growth while the reader is there", () => {
  const view = conversation();
  const prompt = view.row(500);
  const reply = view.row(400);
  view.thread.rendered(prompt);
  expect(view.viewport.scrollTop).toBe(500);
  view.resize(reply, 470);
  expect(view.viewport.scrollTop).toBe(570);
});

it.each([false, true])(
  "hands off from prompt anchoring to live following (end observer: %s)",
  (observeEnd) => {
    const view = conversation(observeEnd);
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
    // The automatic handoff must survive fractional positioning at the input edge.
    view.move(1069.4);
    view.resize(reply, 470);
    expect(view.viewport.scrollTop).toBe(1120);
  },
);

it("preserves the visible row through expansion and prepending after scrolling away", () => {
  const view = conversation();
  const above = view.row(400);
  const reading = view.row(400);
  const reply = view.row(400);
  view.thread.rendered(undefined);
  view.move(450);
  expect(reading.getBoundingClientRect().top).toBe(-50);
  expect(view.jump?.hidden).toBe(false);
  expect(view.jump?.textContent).toBe("");
  expect(view.jump?.getAttribute("aria-label")).toBe("Jump to bottom");
  expect(view.jump?.querySelector("svg")).not.toBeNull();
  view.resize(reply, 520);
  expect(view.viewport.scrollTop).toBe(450);
  view.resize(above, 520);
  expect(view.viewport.scrollTop).toBe(570);
  view.row(160, above);
  view.thread.rendered(undefined);
  view.notifyResize();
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

it("keeps a downward reading move when content resizes before its scroll event", () => {
  const view = conversation();
  view.row(400);
  const reading = view.row(400);
  const reply = view.row(400);
  view.thread.rendered(undefined);
  view.move(450);
  view.move(520, false);
  view.resize(reply, 520);
  expect(view.viewport.scrollTop).toBe(520);
  expect(reading.getBoundingClientRect().top).toBe(-120);
  view.viewport.dispatchEvent(new Event("scroll"));
  view.resize(reply, 600);
  expect(view.viewport.scrollTop).toBe(520);
});

it("lets actual height changes drive follow updates instead of every rendered chunk", () => {
  const view = conversation();
  const prompt = view.row(500);
  const reply = view.row(400);
  view.thread.rendered(prompt);
  const measure = vi.spyOn(view.content, "getBoundingClientRect");
  for (let chunk = 0; chunk < 10; chunk++) view.thread.rendered(prompt);
  expect(measure).not.toHaveBeenCalled();
  view.resize(reply, 470);
  expect(view.viewport.scrollTop).toBe(570);
  expect(measure).toHaveBeenCalled();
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

it("stabilizes scroll during busy tool-call height drops without yo-yo bounce or false pause", () => {
  const view = conversation(true);
  view.content.setAttribute("data-busy", "");
  view.row(700);
  const toolRow = view.row(300);
  view.thread.rendered(undefined);
  expect(view.viewport.scrollTop).toBe(600);

  // Tool transitions running -> completed and folds from 300px down to 40px mid-turn.
  view.resize(toolRow, 40);
  expect(view.viewport.scrollTop).toBe(600);
  expect(view.jump?.hidden).toBe(true);

  // Next tool or streamed text grows into the reserved space without bouncing scrollTop.
  const reply = view.row(120);
  view.notifyResize();
  expect(view.viewport.scrollTop).toBe(600);

  // Once streamed content surpasses the previous floor, live following advances smoothly.
  view.resize(reply, 360);
  expect(view.viewport.scrollTop).toBe(700);

  // If another tool folds right before turn end, ending busy releases the floor cleanly.
  view.resize(toolRow, 28);
  expect(view.viewport.scrollTop).toBe(700);
  view.content.removeAttribute("data-busy");
  view.thread.rendered(undefined);
  expect(view.viewport.scrollTop).toBe(688);
});

it("keeps following when synchronous DOM shrinkage during render clamps scrollTop before growth", () => {
  const view = conversation(true);
  view.content.setAttribute("data-busy", "");
  const workGroup = view.row(600);
  const message = view.row(400);
  view.thread.rendered(undefined);
  expect(view.viewport.scrollTop).toBe(600);

  // Simulate synchronous fold inside ConversationView.render clamping scrollTop to 380,
  // followed by markdown growth in the same render pass before ChatScroll.rendered runs.
  view.setHeight(workGroup, 380);
  expect(view.viewport.scrollTop).toBe(381);
  view.setHeight(message, 680);
  view.content.dataset.clamped = "true";
  view.thread.rendered(undefined);
  expect(view.viewport.scrollTop).toBe(660);
  expect(view.jump?.hidden).toBe(true);

  // Subsequent streaming chunks continue following live to the bottom.
  view.resize(message, 720);
  expect(view.viewport.scrollTop).toBe(700);
});

it("keeps visible text below a partially scrolled-off open work group stationary when the group auto-folds", () => {
  const view = conversation(true);
  view.row(300);
  const workGroup = view.row(240);
  workGroup.dataset.open = "true";
  const reply = view.row(500);
  view.thread.rendered(undefined);
  // Scroll up so workGroup header is at -100px (above viewport) and reply starts at +140px.
  view.move(400);
  expect(workGroup.getBoundingClientRect().top).toBe(-100);
  expect(reply.getBoundingClientRect().top).toBe(140);

  // WorkGroupView auto-folds from 240px down to 28px while reader is reading reply.
  workGroup.dataset.open = "false";
  view.resize(workGroup, 28);
  expect(reply.getBoundingClientRect().top).toBe(140);
  expect(view.viewport.scrollTop).toBe(188);
});

it("does not snap a scrolled-up reader to the bottom when a collapsing tool brings the end marker near view", () => {
  const view = conversation(true);
  view.row(500);
  const collapsible = view.row(500);
  view.thread.rendered(undefined);
  // Reader scrolls up, then nudges slightly downward while still well above the bottom.
  view.move(200);
  view.move(260);
  // Collapsing the 500px card down to 160px makes naturalEnd = 260 without user downward intent.
  view.resize(collapsible, 160);
  view.intersectEnd(true);
  const later = view.row(300);
  view.notifyResize();
  expect(view.viewport.scrollTop).toBe(260);
  expect(later.getBoundingClientRect().height).toBe(300);
});

it("keeps a clicked disclosure card header pinned in the viewport on expand and collapse", () => {
  const view = conversation(true);
  view.content.setAttribute("data-busy", "");
  view.row(500);
  const card = view.row(40);
  const header = document.createElement("button");
  header.type = "button";
  header.setAttribute("aria-expanded", "false");
  header.getBoundingClientRect = () => {
    const rect = card.getBoundingClientRect();
    return new DOMRect(0, rect.top, 300, 28);
  };
  card.append(header);
  const stream = view.row(460);
  view.thread.rendered(undefined);
  expect(view.viewport.scrollTop).toBe(600);
  expect(header.getBoundingClientRect().top).toBe(-100 + 0); // 500 - 600 = -100; move card into view:

  // Resize stream to 260 so card sits comfortably inside the viewport at offset 100px.
  view.content.removeAttribute("data-busy");
  view.thread.rendered(undefined);
  view.resize(stream, 260);
  expect(view.viewport.scrollTop).toBe(400);
  expect(header.getBoundingClientRect().top).toBe(100);

  // User clicks header to expand card from 40px -> 220px while streaming resumes below it.
  view.content.setAttribute("data-busy", "");
  header.addEventListener("click", () => {
    const next = header.getAttribute("aria-expanded") !== "true";
    header.setAttribute("aria-expanded", String(next));
  });
  header.click();
  view.resize(card, 220);
  expect(header.getBoundingClientRect().top).toBe(100);
  expect(view.viewport.scrollTop).toBe(400);

  // Ongoing streaming below the expanded card must not yank the opened card away.
  view.resize(stream, 420);
  expect(header.getBoundingClientRect().top).toBe(100);
  expect(view.viewport.scrollTop).toBe(400);

  // Clicking a nested "Show less" toggle inside an open card keeps the toggle pinned when content above it shrinks.
  const showLess = document.createElement("button");
  showLess.type = "button";
  showLess.setAttribute("aria-expanded", "true");
  let innerOffset = 180;
  showLess.getBoundingClientRect = () => {
    const rect = card.getBoundingClientRect();
    return new DOMRect(0, rect.top + innerOffset, 300, 24);
  };
  card.append(showLess);
  expect(showLess.getBoundingClientRect().top).toBe(280);
  showLess.click();
  innerOffset = 40;
  view.resize(card, 80);
  expect(showLess.getBoundingClientRect().top).toBe(280);
  expect(view.viewport.scrollTop).toBe(260);
});
