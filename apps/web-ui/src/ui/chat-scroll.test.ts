// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { ChatScroll } from "./chat-scroll.js";

/**
 * A 500px-high conversation. The test sets the content's height (the 48px margin included);
 * the room the class adds is read back from `--chat-room`, as the CSS padding would add it.
 */
function conversation(frames: (() => void)[] | null = null) {
  const panel = document.createElement("div");
  const scroller = document.createElement("div");
  const bar = document.createElement("div");
  bar.className = "hilo-thin-scrollbar";
  panel.append(scroller, bar);
  document.body.append(panel);
  let content = 300;
  let top = 0;
  let clock = 10_000;
  const room = () => Number.parseFloat(scroller.style.getPropertyValue("--chat-room")) || 0;
  const height = () => content + room();
  Object.defineProperty(scroller, "clientHeight", { get: () => 500 });
  Object.defineProperty(scroller, "scrollHeight", { get: () => height() });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => top,
    // As a browser does: never past the end of what can be scrolled.
    set: (value: number) => {
      top = Math.max(0, Math.min(value, height() - 500));
    },
  });
  // A smooth scroll lands where it was sent (its path does not matter here).
  scroller.scrollTo = ((options: ScrollToOptions) => {
    scroller.scrollTop = options.top ?? 0;
  }) as typeof scroller.scrollTo;
  scroller.getBoundingClientRect = () => ({ top: 0 }) as DOMRect;
  const scroll = new ChatScroll(scroller, {
    userMessages: 'article[data-role="user"]',
    frame: (callback) => frames?.push(callback),
    later: () => {},
    now: () => clock,
  });
  const settle = (ms = 1000) => {
    clock += ms;
    scroll.update();
  };
  return {
    scroll,
    scroller,
    room,
    top: () => top,
    /** The content is now `to` px high (an answer growing, or something folding). */
    grow(to: number, clampBeforeUpdate = false) {
      content = to;
      if (clampBeforeUpdate) scroller.scrollTop = top;
      scroll.update();
    },
    send(at: number) {
      scroll.sending();
      const article = document.createElement("article");
      article.dataset.role = "user";
      article.getBoundingClientRect = () => ({ top: at - top }) as DOMRect;
      scroller.append(article);
      content = at + 40 + 48;
      scroll.update();
      settle();
    },
    /** The reader scrolls with the wheel or trackpad to `to`, by small steps. */
    wheel(to: number) {
      const step = to > top ? 3 : -3;
      while (Math.abs(top - to) > 3) {
        const before = top;
        scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: step }));
        scroller.scrollTop = top + step;
        scroller.dispatchEvent(new Event("scroll"));
        // The answer keeps arriving between their steps.
        scroll.update();
        if (top === before) break;
      }
    },
    dragScrollbar(to: number) {
      bar.dispatchEvent(new Event("pointerdown", { bubbles: true }));
      scroller.scrollTop = to;
      scroller.dispatchEvent(new Event("scroll"));
      scroll.update();
      document.dispatchEvent(new Event("pointerup"));
    },
    settle,
  };
}

describe("a conversation while an answer is written", () => {
  it.each(["button", "summary"] as const)(
    "keeps the scroll position when a %s expands and folds",
    (tag) => {
      const chat = conversation();
      chat.grow(1300);
      const header = document.createElement(tag);
      const icon = document.createElement("span");
      header.append(icon);
      if (tag === "button") {
        header.setAttribute("aria-expanded", "false");
        chat.scroller.append(header);
      } else {
        const details = document.createElement("details");
        details.append(header);
        chat.scroller.append(details);
      }

      header.addEventListener("click", () => chat.grow(1600), { once: true });
      icon.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      chat.grow(1750);
      chat.settle();
      expect(chat.top()).toBe(800);

      header.addEventListener("click", () => chat.grow(1450), { once: true });
      header.click();
      chat.grow(1300);
      chat.settle();
      expect(chat.top()).toBe(800);

      chat.wheel(650);
      chat.wheel(800);
      chat.settle();
      chat.grow(1500);
      expect(chat.top()).toBe(1000);
      chat.scroll.destroy();
      chat.scroller.parentElement?.remove();
    },
  );

  it("holds a sent message at the top with just enough room, then follows the end without a jump", () => {
    const chat = conversation();
    chat.send(300);
    // A = 300 − 12: the message 12px under the top; R = A + V − content = 288 + 500 − 388.
    expect(chat.top()).toBe(288);
    expect(chat.room()).toBe(400);
    chat.grow(600);
    expect(chat.top()).toBe(288);
    // The answer takes the room's place: the total height does not change.
    expect(chat.room()).toBe(188);
    // Something above folds (a finished tool group): the content shrinks, the view stays.
    chat.grow(540);
    expect(chat.top()).toBe(288);
    // The answer reaches a view past the message (H − R − A ≥ V): the room goes, E = A.
    chat.grow(788);
    expect(chat.room()).toBe(0);
    expect(chat.top()).toBe(288);
    // From there the view follows the end: T = E = H − V.
    chat.grow(1000);
    expect(chat.top()).toBe(500);
  });

  it("follows a stream down without reversing when rendered content reflows", () => {
    const frames: (() => void)[] = [];
    const chat = conversation(frames);
    const advanceFrames = () => {
      for (let i = 0; i < 40 && frames.length; i += 1) {
        for (const run of frames.splice(0)) run();
      }
    };
    chat.grow(1500);
    chat.scroll.setStreaming(true);
    chat.grow(1524, true);
    for (const run of frames.splice(0)) run();
    const beforeShrink = chat.top();
    expect(beforeShrink).toBeGreaterThan(1000);

    chat.grow(1390, true);
    advanceFrames();
    expect(chat.top()).toBe(beforeShrink);
    chat.grow(1570, true);
    advanceFrames();
    expect(chat.top()).toBe(1070);

    chat.grow(1490, true);
    advanceFrames();
    expect(chat.top()).toBe(1070);
    chat.scroll.setStreaming(false);
    advanceFrames();
    expect(chat.top()).toBe(990);
    expect(chat.room()).toBe(0);
    chat.scroll.destroy();
    chat.scroller.parentElement?.remove();
  });

  it("keeps the sent message pinned through a streaming shrink before the answer fills the view", () => {
    const chat = conversation();
    chat.send(300);
    chat.scroll.setStreaming(true);
    chat.grow(350, true);
    expect(chat.top()).toBe(288);
    chat.grow(650, true);
    expect(chat.top()).toBe(288);
    chat.scroll.destroy();
    chat.scroller.parentElement?.remove();
  });

  it("never fights the reader's scrolling while the answer grows", () => {
    const chat = conversation();
    chat.grow(1500);
    expect(chat.top()).toBe(1000);
    // Small trackpad steps up, with the answer growing between them: each step stays.
    chat.wheel(900);
    expect(chat.top()).toBeLessThanOrEqual(903);
    chat.grow(1600);
    chat.settle();
    // They left the end: the view stays where they put it.
    expect(chat.top()).toBeLessThanOrEqual(903);
    chat.grow(1800);
    expect(chat.top()).toBeLessThanOrEqual(903);
  });

  it("follows again once the reader comes back to the end", () => {
    const chat = conversation();
    chat.grow(1500);
    chat.wheel(600);
    chat.settle();
    chat.wheel(990);
    chat.settle();
    chat.grow(1700);
    expect(chat.top()).toBe(1200);
  });

  it("lets the reader scroll while a sent message is held at the top", () => {
    const chat = conversation();
    chat.grow(900);
    chat.send(900);
    expect(chat.top()).toBe(888);
    // Up, to read what came before: allowed, and kept.
    chat.wheel(500);
    chat.grow(1000);
    chat.settle();
    expect(chat.top()).toBeLessThanOrEqual(503);
    // The room stays while the answer is short: the message can still be held at the top.
    expect(chat.room()).toBe(388);
  });

  it("has no empty space under a held message to scroll into", () => {
    const chat = conversation();
    chat.send(300);
    // The reader tries to go further down: the end is the held message itself (H − V = A).
    chat.wheel(600);
    expect(chat.top()).toBe(288);
    chat.settle();
    expect(chat.top()).toBe(288);
  });

  it("slides up to a new line of the answer over a few frames instead of jumping", () => {
    const frames: (() => void)[] = [];
    const chat = conversation(frames);
    chat.grow(1500);
    for (const run of frames.splice(0)) run();
    expect(chat.top()).toBe(1000);
    // One more line (24px): not placed at once, but reached within a few frames.
    chat.grow(1524);
    expect(chat.top()).toBe(1000);
    const seen: number[] = [];
    for (let i = 0; i < 30 && frames.length; i++) {
      for (const run of frames.splice(0)) run();
      seen.push(chat.top());
    }
    expect(seen[0]).toBeGreaterThan(1000);
    expect(seen[0]).toBeLessThan(1024);
    expect(chat.top()).toBe(1024);
  });

  it("counts dragging the scrollbar as the reader's scrolling", () => {
    const chat = conversation();
    chat.grow(1500);
    chat.dragScrollbar(300);
    chat.settle();
    chat.grow(1700);
    expect(chat.top()).toBe(300);
  });
});
