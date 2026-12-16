// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { Picker } from "../../src/settings/controls.js";

afterEach(() => {
  vi.restoreAllMocks();
  document.body.replaceChildren();
});

function mount(top: number) {
  const panel = document.createElement("section");
  panel.className = "hilo-settings-main";
  const picker = new Picker(document, {
    label: "Mode",
    labelId: "mode",
    values: ["One", "Two", "Three"],
    current: "Two",
    onChoose: () => {},
  });
  document.body.append(panel);
  panel.append(picker.element);
  const trigger = panel.querySelector("button");
  const menu = panel.querySelector<HTMLElement>('[role="menu"]');
  if (!trigger || !menu) throw Error("Missing picker");
  vi.spyOn(panel, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 40, 400, 300));
  vi.spyOn(picker.element, "getBoundingClientRect").mockReturnValue(new DOMRect(0, top, 100, 28));
  Object.defineProperty(menu, "offsetHeight", { value: 150 });
  return { trigger, menu, picker };
}

it("opens toward free space and keeps focus changes from scrolling Settings", () => {
  const { trigger, menu } = mount(300);
  const focus = vi.spyOn(HTMLElement.prototype, "focus");
  trigger.click();
  expect(menu.dataset.placement).toBe("above");
  expect(document.activeElement?.textContent).toBe("Two");
  menu.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown" }));
  expect(document.activeElement?.textContent).toBe("Three");
  menu.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
  expect(document.activeElement).toBe(trigger);
  expect(focus.mock.calls).toEqual([
    [{ preventScroll: true }],
    [{ preventScroll: true }],
    [{ preventScroll: true }],
  ]);
});

it("limits a tall menu to the pane and scrolls inside it for keyboard navigation", () => {
  const { trigger, menu, picker } = mount(170);
  Object.defineProperties(menu, { clientHeight: { value: 132 }, scrollHeight: { value: 150 } });
  vi.spyOn(menu, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 204, 150, 132));
  const last = menu.lastElementChild;
  const selected = menu.querySelector('[aria-checked="true"]');
  if (!selected) throw Error("Missing current choice");
  vi.spyOn(selected, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 250, 150, 28));
  if (!last) throw Error("Missing last choice");
  vi.spyOn(last, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 320, 150, 34));
  trigger.click();
  expect(menu.dataset.placement).toBe("below");
  expect(menu.style.maxHeight).toBe("132px");
  menu.dispatchEvent(new KeyboardEvent("keydown", { key: "End" }));
  expect(document.activeElement).toBe(last);
  expect(menu.scrollTop).toBe(18);
  picker.close();
});
