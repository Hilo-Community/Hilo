// @vitest-environment happy-dom
import { expect, it } from "vitest";
import { attachThinScrollbar } from "../../src/ui/thin-scrollbar.js";

it("follows a chat that grows in place, and spans only the scroller inside its panel", async () => {
  const panel = document.createElement("div");
  const scroller = document.createElement("div");
  panel.append(scroller);
  document.body.append(panel);
  let height = 100;
  Object.defineProperty(scroller, "clientHeight", { get: () => 400 });
  Object.defineProperty(scroller, "scrollHeight", { get: () => height });
  Object.defineProperty(scroller, "offsetTop", { get: () => 30 });
  const bar = attachThinScrollbar(panel, scroller, "y", {
    alignToScroller: true,
    followContent: true,
  });
  const track = panel.querySelector<HTMLElement>(".hilo-thin-scrollbar");
  expect(track?.dataset.scrollable).toBe("false");
  expect(track?.style.top).toBe("38px");
  expect(track?.style.height).toBe("384px");
  // New messages arrive: no scroll event, yet the thumb appears.
  height = 2000;
  scroller.append(document.createElement("article"));
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(track?.dataset.scrollable).toBe("true");
  expect(track?.querySelector<HTMLElement>(".hilo-thin-scrollbar-thumb")?.style.height).toBe(
    "20.00%",
  );
  bar.destroy();
  expect(panel.querySelector(".hilo-thin-scrollbar")).toBeNull();
});
