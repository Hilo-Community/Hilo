// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { readAgentPreferences } from "../state/agent-preferences.js";
import { AgentsPanel } from "./agents-panel.js";

describe("AgentsPanel", () => {
  afterEach(() => localStorage.clear());

  it("describes each way of sending and offers Steer as unavailable", () => {
    const panel = new AgentsPanel(document);
    const items = () => [
      ...panel.element.querySelectorAll<HTMLButtonElement>(
        '[aria-label="New Messages"] [role="menuitemradio"]',
      ),
    ];
    expect(items().map((item) => item.disabled)).toEqual([true, false, false]);
    expect(items()[1]?.textContent).toContain("Send after the agent finishes");
    expect(panel.element.textContent).toContain("Execution and Approvals");
    expect(panel.element.querySelectorAll('[role="switch"]')).toHaveLength(1);
    items()[2]?.click();
    expect(readAgentPreferences(document).newMessages).toBe("Interrupt");
    panel.destroy();
  });
});
