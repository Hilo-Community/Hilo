import { HiloWelcomeStage, applyOnboardingStageChoices } from "@hilo/web-ui";
import { invoke } from "@tauri-apps/api/core";

/**
 * Mounts the transparent, borderless macOS/OS-level First-Run Onboarding Stage (`?view=onboarding`).
 * - Detects installed ACP agents via `detect_local_acp_agents_command` and pre-enables them (`On`).
 * - Reports live card bounds (including after top-bar drag) to Rust so clicks outside the 840x530 card
 *   pass seamlessly through to the OS desktop.
 * - On "Open Hilo", persists theme, keymap, and enabled ACP agents, plays the smooth 280ms exit fade,
 *   and reveals the already-warmed main Hilo window.
 */
export function mountFirstRunOnboardingWindow(rootElement: HTMLElement): () => void {
  rootElement.replaceChildren();
  document.documentElement.dataset.transparentStage = "true";

  const host = document.createElement("div");
  host.style.position = "fixed";
  host.style.inset = "0";
  host.style.background = "transparent";

  let finishing = false;

  const reportCardBounds = () => {
    const cardEl = stage.getOpenedCardElement();
    if (!cardEl) return;
    const rect = cardEl.getBoundingClientRect();
    if (rect.width >= 300) {
      void invoke("report_onboarding_card_bounds_command", {
        x: rect.left,
        y: rect.top,
        width: rect.width,
        height: rect.height,
      }).catch(() => undefined);
    }
  };

  const stage = new HiloWelcomeStage({
    onCardMoved: () => reportCardBounds(),
    onStateChange: () => requestAnimationFrame(reportCardBounds),
    onContinueSetup: () => {
      if (finishing) return;
      finishing = true;
      const saved = applyOnboardingStageChoices(document, stage.getState());
      void stage.playExitTransition().then(async () => {
        await invoke("complete_first_run_onboarding_command", {
          preferencesJson: JSON.stringify(saved),
        }).catch(() => undefined);
      });
    },
  });

  stage.mount(host);
  rootElement.append(host);

  void invoke<string[]>("detect_local_acp_agents_command")
    .then((detectedIds) => {
      if (Array.isArray(detectedIds)) {
        stage.setDetectedAcpAgents(detectedIds);
      }
    })
    .catch(() => undefined);

  const boundsPoll = window.setInterval(reportCardBounds, 450);
  window.addEventListener("resize", reportCardBounds);

  return () => {
    window.clearInterval(boundsPoll);
    window.removeEventListener("resize", reportCardBounds);
    delete document.documentElement.dataset.transparentStage;
    stage.destroy();
    host.remove();
  };
}
