// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { AppearancePanel } from "../../src/settings/panels/appearance-panel.js";
import { UiPreferences, watchTheme } from "../../src/stores/preferences/ui-preferences.js";
import { celebrate } from "../../src/ui/confetti.js";

const themeButton = (panel: AppearancePanel) =>
  panel.element.querySelector<HTMLButtonElement>(".hilo-general-trigger") as HTMLButtonElement;

describe("AppearancePanel", () => {
  afterEach(() => localStorage.clear());

  it("picks the theme from the menu and follows changes made elsewhere", () => {
    const preferences = new UiPreferences(localStorage);
    const panel = new AppearancePanel(document, preferences);
    expect(themeButton(panel).textContent).toBe("Dark");
    [...panel.element.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')]
      .find((item) => item.textContent === "System")
      ?.click();
    expect(preferences.getState().theme).toBe("system");
    preferences.setTheme("light");
    expect(themeButton(panel).textContent).toBe("Light");
    panel.destroy();
  });

  it("applies the conversation options to the document", () => {
    const preferences = new UiPreferences(localStorage);
    const stop = watchTheme(document, preferences);
    const panel = new AppearancePanel(document, preferences);
    const [density, width] = [
      ...panel.element.querySelectorAll<HTMLInputElement>('input[type="range"]'),
    ];
    if (!density || !width) throw new Error("missing sliders");
    density.value = "0";
    density.dispatchEvent(new Event("input"));
    expect(panel.element.querySelector(".hilo-density-preview")?.textContent).toBe(
      "Edited 2 files, ran 2 commands",
    );
    width.value = "1000";
    width.dispatchEvent(new Event("input"));
    for (const button of panel.element.querySelectorAll<HTMLButtonElement>('[role="switch"]'))
      button.click();
    const root = document.documentElement;
    expect(root.dataset.toolDensity).toBe("compact");
    expect(root.style.getPropertyValue("--hilo-chat-width")).toBe("1000px");
    expect(root.dataset.codeWrap).toBe("true");
    expect(root.dataset.diffBackgrounds).toBe("false");
    expect(new UiPreferences(localStorage).getState().chatWidthPx).toBe(1000);
    panel.destroy();
    stop();
  });

  it("steps zoom and code size and picks fonts", () => {
    const preferences = new UiPreferences(localStorage);
    const stop = watchTheme(document, preferences);
    const panel = new AppearancePanel(document, preferences);
    const click = (label: string) =>
      panel.element.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)?.click();
    click("Increase Zoom");
    click("Decrease Code Font Size");
    [...panel.element.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')]
      .find((item) => item.textContent === "Monaco")
      ?.click();
    expect(preferences.getState().zoomPercent).toBe(110);
    const root = document.documentElement;
    expect(root.style.getPropertyValue("--hilo-code-size")).toBe("12px");
    expect(root.style.getPropertyValue("--hilo-code-font")).toBe("Monaco, monospace");
    expect(root.hasAttribute("data-ui-font")).toBe(false);
    panel.destroy();
    stop();
  });

  it("reduces motion on request, which also silences the confetti", () => {
    const preferences = new UiPreferences(localStorage);
    const stop = watchTheme(document, preferences);
    celebrate(document);
    expect(document.querySelector(".hilo-confetti")).not.toBeNull();
    document.querySelector(".hilo-confetti")?.remove();
    const panel = new AppearancePanel(document, preferences);
    [...panel.element.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')]
      .find((item) => item.textContent === "On")
      ?.click();
    expect(document.documentElement.dataset.reduceMotion).toBe("true");
    celebrate(document);
    expect(document.querySelector(".hilo-confetti")).toBeNull();
    panel.destroy();
    stop();
  });
});
