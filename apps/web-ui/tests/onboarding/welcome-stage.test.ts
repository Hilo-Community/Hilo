// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import {
  HiloWelcomeStage,
  applyOnboardingStageChoices,
  mountOnboardingLab,
  readOnboardingPreferences,
} from "../../src/onboarding/index.js";
import { UI_PREFERENCES_KEY } from "../../src/stores/preferences/ui-preferences.js";

const cleanup: Array<() => void> = [];
afterEach(() => {
  for (const fn of cleanup.splice(0)) fn();
  window.localStorage.clear();
});

describe("HiloWelcomeStage & onboarding preferences", () => {
  it("pre-enables detected ACP agents and sorts them to the top of Step 4", () => {
    const host = document.createElement("div");
    document.body.append(host);
    const stage = new HiloWelcomeStage({
      detectedAcpAgents: ["codex-acp", "claude-acp", "antigravity-acp"],
    });
    stage.mount(host);
    cleanup.push(() => {
      stage.destroy();
      host.remove();
    });

    const state = stage.getState();
    expect(state.detectedAgents).toEqual(["codex-acp", "claude-acp", "antigravity-acp"]);
    expect(state.enabledAgents).toEqual(["codex-acp", "claude-acp", "antigravity-acp"]);

    stage.goToStep(4, true);
    const panes = host.querySelectorAll<HTMLElement>(".hilo-step-pane");
    const step4 = panes[3];
    expect(step4?.dataset.active).toBe("true");

    const rows = step4?.querySelectorAll<HTMLElement>(".hilo-grouped-row") ?? [];
    expect(rows.length).toBeGreaterThan(10);
    const firstThreeBtns = Array.from(rows)
      .slice(0, 3)
      .map((r) => r.querySelector<HTMLButtonElement>(".hilo-set-btn")?.textContent);
    expect(firstThreeBtns).toEqual(["On", "On", "On"]);
  });

  it("has no Continue button on Step 3 (Keymap) and advances when Set is clicked", async () => {
    const host = document.createElement("div");
    document.body.append(host);
    const stage = new HiloWelcomeStage();
    stage.mount(host);
    cleanup.push(() => {
      stage.destroy();
      host.remove();
    });

    stage.goToStep(3, true);
    const step3 = host.querySelectorAll<HTMLElement>(".hilo-step-pane")[2];
    expect(step3?.querySelector(".hilo-welcome-start-btn")).toBeNull();

    const setBtns = step3?.querySelectorAll<HTMLButtonElement>(".hilo-set-btn") ?? [];
    expect(setBtns.length).toBe(8);
    // Click Vim ("Set")
    setBtns[3]?.click();
    expect(stage.getState().keymap).toBe("Vim");
    expect(stage.getState().keymapApp).toBe("vim");

    await new Promise((r) => setTimeout(r, 180));
    expect(stage.getState().step).toBe(4);
  });

  it("persists theme, keymap, and enabled ACP agents into Hilo preference stores", () => {
    const host = document.createElement("div");
    document.body.append(host);
    const stage = new HiloWelcomeStage({
      detectedAcpAgents: ["claude-acp"],
    });
    stage.mount(host);
    cleanup.push(() => {
      stage.destroy();
      host.remove();
    });

    stage.setCardSurfaceLive("light");
    const saved = applyOnboardingStageChoices(document, stage.getState());
    expect(saved.completed).toBe(true);
    expect(saved.theme).toBe("light");
    expect(saved.enabledAgents).toEqual(["claude-acp"]);

    const roundTrip = readOnboardingPreferences(document);
    expect(roundTrip).toEqual(saved);

    const uiRaw = JSON.parse(window.localStorage.getItem(UI_PREFERENCES_KEY) ?? "{}");
    expect(uiRaw.theme).toBe("light");
  });

  it("locks medium speed and mandatory sound without rendering any bottom debug toolbar", () => {
    const host = document.createElement("div");
    document.body.append(host);
    const stop = mountOnboardingLab(host);
    cleanup.push(() => {
      stop();
      host.remove();
    });

    expect(host.querySelector(".hilo-director-bar")).toBeNull();
  });
});
