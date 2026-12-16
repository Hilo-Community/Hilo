// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { AgentStore } from "../../src/agent/store.js";
import { ConversationView } from "../../src/agent/views/conversation-view.js";
import { TextReveal } from "../../src/agent/views/text-reveal.js";

/** The cadence measured from Claude: ~12 characters every 50 ms, a pause, then a burst. */
function claudeLike(): { at: number; chars: number }[] {
  const parts: { at: number; chars: number }[] = [];
  let at = 0;
  for (let round = 0; round < 8; round++) {
    for (let i = 0; i < 5; i++) {
      at += 50;
      parts.push({ at, chars: 12 });
    }
    at += 270;
    for (let i = 0; i < 5; i++) parts.push({ at, chars: 12 });
  }
  return parts;
}

describe("pacing a streaming answer", () => {
  it("shows text every frame, without long stills or big jumps, and stays close behind", () => {
    const parts = claudeLike();
    const pace = new TextReveal(0, 0);
    let received = 0;
    let next = 0;
    const steps: number[] = [];
    const lags: number[] = [];
    let shown = 0;
    const end = (parts.at(-1)?.at ?? 0) + 1000;
    for (let now = 0; now <= end; now += 16) {
      while (next < parts.length && (parts[next]?.at ?? 0) <= now) {
        received += parts[next]?.chars ?? 0;
        pace.push(received, now);
        next++;
      }
      if (next === parts.length) pace.finish();
      const before = shown;
      shown = pace.step(now);
      if (received > 0 && next < parts.length) {
        steps.push(shown - before);
        lags.push(received - shown);
      }
    }
    expect(shown).toBe(received);
    // Moving on almost every frame while text streams...
    const still = steps.filter((step) => step === 0).length;
    expect(still / steps.length).toBeLessThan(0.1);
    // ...by a few characters, never a line at once (a burst is 60 characters)...
    expect(Math.max(...steps)).toBeLessThanOrEqual(20);
    // ...and never more than about a quarter of a second behind.
    expect(Math.max(...lags)).toBeLessThan(90);
  });
  it("does not type out a huge part slowly", () => {
    const pace = new TextReveal(0, 0);
    pace.push(5000, 0);
    expect(pace.step(16)).toBeGreaterThanOrEqual(4400);
  });
  it("shows the rest quickly once the answer is complete", () => {
    const pace = new TextReveal(0, 0);
    pace.push(300, 0);
    pace.finish();
    let now = 0;
    while (!pace.done) {
      now += 16;
      pace.step(now);
    }
    expect(now).toBeLessThanOrEqual(16 * 30);
  });
});

describe("an answer on screen", () => {
  const button = (label: string) => {
    const b = document.createElement("button");
    b.textContent = label;
    return b;
  };
  const actions = { openLocation() {}, answer() {} };
  const chunk = (text: string) => ({
    type: "update" as const,
    update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } },
  });

  it("is typed out over frames while it streams, and is whole when the turn ends", () => {
    const frames: (() => void)[] = [];
    let clock = 0;
    const view = new ConversationView(
      (callback) => frames.push(callback),
      () => clock,
    );
    const store = new AgentStore((callback) => callback());
    const root = document.createElement("div");
    const text = () => root.querySelector('article[data-role="assistant"]')?.textContent ?? "";
    store.enqueue({ type: "message", role: "user", text: "hola" });
    store.enqueue(chunk("Hola, "));
    view.render(root, store.getState(), button, actions);
    expect(text()).toBe("Hola,");
    store.enqueue(chunk("esto llega de golpe en un trozo bastante largo."));
    view.render(root, store.getState(), button, actions);
    // Not drawn at once: it appears over the next frames.
    expect(text()).toBe("Hola,");
    const seen: number[] = [];
    for (let i = 0; i < 3; i++) {
      clock += 16;
      frames.shift()?.();
      seen.push(text().length);
    }
    expect(seen[0]).toBeGreaterThan(5);
    expect(seen[2]).toBeGreaterThan(seen[0] ?? 0);
    expect(seen[2]).toBeLessThan(53);
    store.enqueue({ type: "update", update: { sessionUpdate: "turn_complete" } });
    view.render(root, store.getState(), button, actions);
    while (frames.length) {
      clock += 16;
      frames.shift()?.();
    }
    expect(text()).toBe("Hola, esto llega de golpe en un trozo bastante largo.");
  });
  it("draws saved answers whole, without typing them out", () => {
    const frames: (() => void)[] = [];
    const view = new ConversationView((callback) => frames.push(callback));
    const store = new AgentStore((callback) => callback());
    const root = document.createElement("div");
    store.enqueue({ type: "message", role: "assistant", text: "Respuesta guardada." });
    store.enqueue({ type: "update", update: { sessionUpdate: "turn_complete" } });
    view.render(root, store.getState(), button, actions);
    expect(root.textContent).toContain("Respuesta guardada.");
    expect(frames).toHaveLength(0);
  });
});
