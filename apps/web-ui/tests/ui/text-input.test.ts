// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { textInput } from "../../src/ui/text-input.js";

afterEach(() => {
  document.body.replaceChildren();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it("measures only the clicked position when WebKit briefly focuses at offset zero", () => {
  vi.useFakeTimers();
  const input = textInput(document);
  document.body.append(input);
  input.value = "abcdefghijk";
  input.focus();
  input.blur();
  input.setSelectionRange(0, 0);
  const measure = vi.spyOn(Range.prototype, "setStart");
  input.focus();
  input.setSelectionRange(5, 5);
  input.dispatchEvent(new Event("selectionchange"));
  expect(measure).not.toHaveBeenCalled();
  vi.advanceTimersToNextFrame();
  expect(measure).toHaveBeenCalledExactlyOnceWith(expect.any(Text), 5);
  input.blur();
  expect(input.style.getPropertyValue("--hilo-caret-x")).toBe("");
});

it("restarts the focused field's blink when the window regains focus", () => {
  vi.useFakeTimers();
  const search = textInput(document);
  const settings = textInput(document);
  document.body.append(search, settings);
  const blink = { animationName: "hilo-caret-blink", currentTime: 700, play: vi.fn() };
  Object.defineProperty(settings, "getAnimations", { value: () => [blink] });
  search.focus();
  settings.value = "abcdef";
  settings.focus();
  settings.setSelectionRange(3, 3);
  vi.advanceTimersToNextFrame();
  blink.currentTime = 700;
  blink.play.mockClear();
  window.dispatchEvent(new Event("focus"));
  vi.advanceTimersToNextFrame();
  expect(blink.currentTime).toBe(0);
  expect(blink.play).toHaveBeenCalledOnce();
  expect(settings.selectionStart).toBe(3);
  expect(search.style.getPropertyValue("--hilo-caret-x")).toBe("");
});
