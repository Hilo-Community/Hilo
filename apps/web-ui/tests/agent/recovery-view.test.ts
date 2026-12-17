// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import { classifyAcpError } from "../../src/agent/tools/diagnostics.js";
import { ConnectionDiagnosticView, RecoveryView } from "../../src/agent/views/recovery-view.js";

describe("ConnectionDiagnosticView", () => {
  it("renders title, explanation, troubleshooting hint, collapsible redacted details, and action buttons", () => {
    const view = new ConnectionDiagnosticView(document);
    const park = document.createElement("div");
    const retry = document.createElement("button");
    retry.textContent = "Retry";
    park.append(retry);

    const onReauthenticate = vi.fn();
    const onOpenSettings = vi.fn();
    const diagnostic = classifyAcpError(
      "401 Unauthorized: Bearer sk-proj-supersecretkey1234567890",
      "Codex",
    );

    view.render(diagnostic, {
      retryButton: retry,
      onReauthenticate,
      onOpenSettings,
      settingsLabel: "Open External Agents",
    });

    expect(view.element.hidden).toBe(false);
    expect(view.element.getAttribute("role")).toBe("alert");
    expect(view.element.getAttribute("aria-live")).toBe("polite");
    expect(view.element.querySelector(".hilo-agent-diagnostic-title")?.textContent).toBe(
      "Authentication required for Codex",
    );
    expect(view.element.querySelector(".hilo-agent-diagnostic-hint")?.textContent).toContain(
      "Settings → External Agents",
    );

    const details = view.element.querySelector<HTMLDetailsElement>("details");
    expect(details).not.toBeNull();
    expect(details?.open).toBe(false);
    expect(details?.querySelector("pre")?.textContent).toContain("[REDACTED]");
    expect(details?.querySelector("pre")?.textContent).not.toContain("sk-proj-supersecretkey");

    const buttons = [...view.element.querySelectorAll("button")];
    expect(buttons.map((b) => b.textContent)).toEqual([
      "Retry",
      "Sign in again",
      "Open External Agents",
    ]);

    buttons[1]?.click();
    expect(onReauthenticate).toHaveBeenCalledOnce();
    buttons[2]?.click();
    expect(onOpenSettings).toHaveBeenCalledOnce();

    // Preserves open <details> state across identical re-renders.
    if (details) details.open = true;
    view.render(diagnostic, {
      retryButton: retry,
      onReauthenticate,
      onOpenSettings,
      settingsLabel: "Open External Agents",
    });
    expect(view.element.querySelector("details")?.open).toBe(true);

    // Clearing hides the recovery card and parks the Retry button back into its status container.
    view.clear(park, retry);
    expect(view.element.hidden).toBe(true);
    expect(park.contains(retry)).toBe(true);
  });
});

describe("RecoveryView", () => {
  it("renders dormant proposals and reconcilable ToolBroker intents and hides when empty", () => {
    const view = new RecoveryView(document);
    const verifyProposal = vi.fn();
    const dismissProposal = vi.fn();
    const reconcileIntent = vi.fn();
    const openLocation = vi.fn();
    const makeButton = (label: string, click: () => void, className = "") => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = className;
      btn.textContent = label;
      btn.addEventListener("click", click);
      return btn;
    };

    view.render(
      [
        {
          setId: "set-1",
          taskId: "task-1",
          agentId: "codex",
          state: "dormantPending",
          createdAtMs: 100,
          edits: [
            {
              id: "edit-1",
              path: "src/app.ts",
              baseContentHash: "blake3-abc",
              oldText: "const x = 1;",
              newText: "const x = 2;",
            },
          ],
        },
      ],
      [
        {
          taskId: "task-1",
          idempotencyKey: "key-1",
          toolName: "cargo test",
          request: "cargo test --workspace",
          state: "requiresReconciliation",
          reservedToolCalls: 1,
          reservedTokens: 0,
          reservedCpuMs: 500,
          reservedCostUsdMicros: 0,
          recordedAtMs: 200,
        },
      ],
      makeButton,
      { openLocation, verifyProposal, dismissProposal, reconcileIntent },
    );

    expect(view.element.hidden).toBe(false);
    expect(view.element.querySelectorAll(".hilo-agent-reconcile-card")).toHaveLength(1);
    expect(view.element.querySelectorAll(".hilo-agent-recovery-card")).toHaveLength(1);

    const buttons = [...view.element.querySelectorAll("button")];
    buttons.find((b) => b.textContent === "src/app.ts")?.click();
    expect(openLocation).toHaveBeenCalledWith("src/app.ts", 1);

    buttons.find((b) => b.textContent?.includes("Verify"))?.click();
    expect(verifyProposal).toHaveBeenCalledWith("set-1");

    view.render([], [], makeButton, {
      openLocation,
      verifyProposal,
      dismissProposal,
      reconcileIntent,
    });
    expect(view.element.hidden).toBe(true);
  });
});
