import { HiloWelcomeStage, applyOnboardingStageChoices } from "@hilo/web-ui";
import { invoke } from "@tauri-apps/api/core";

/**
 * Mounts the transparent, borderless macOS/OS-level First-Run Onboarding Stage (`?view=onboarding`).
 * - Mounts 100% transparent (`deferAutoStart: true`), waits two animation frames so WebKit paints
 *   a completely clear buffer, reveals the native window via `onboarding_stage_ready_command`
 *   (preventing any opaque window flash), and starts Beat 0 choreography + audio immediately.
 * - Detects installed ACP agents via `detect_local_acp_agents_command` without touching Keychain or TCC folders.
 * - On "Open Hilo", persists theme, keymap, and enabled ACP agents, plays the smooth 280ms exit fade,
 *   and spawns the clean main Hilo window.
 */
export function mountFirstRunOnboardingWindow(rootElement: HTMLElement): () => void {
  rootElement.replaceChildren();
  document.documentElement.dataset.transparentStage = "true";
  document.documentElement.style.background = "transparent";
  document.body.style.background = "transparent";

  const host = document.createElement("div");
  host.style.position = "fixed";
  host.style.inset = "0";
  host.style.background = "transparent";

  let finishing = false;
  let unmounted = false;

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
    deferAutoStart: true,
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

  // Use setTimeout (never suspended on hidden macOS WKWebViews, unlike requestAnimationFrame!)
  // so `onboarding_stage_ready_command` reveals the already-transparent NSWindow immediately,
  // then start Beat 0 choreography on the next visible frame.
  let started = false;
  const startTimer = window.setTimeout(() => {
    if (unmounted) return;
    void invoke("onboarding_stage_ready_command")
      .catch(() => undefined)
      .finally(() => {
        if (unmounted || started) return;
        started = true;
        requestAnimationFrame(() => {
          if (!unmounted) {
            stage.replayAll();
          }
        });
      });
  }, 16);

  void invoke<string[]>("detect_local_acp_agents_command")
    .then((detectedIds) => {
      if (!unmounted && Array.isArray(detectedIds)) {
        stage.setDetectedAcpAgents(detectedIds);
      }
    })
    .catch(() => undefined);

  const boundsPoll = window.setInterval(reportCardBounds, 450);
  window.addEventListener("resize", reportCardBounds);

  return () => {
    unmounted = true;
    window.clearTimeout(startTimer);
    window.clearInterval(boundsPoll);
    window.removeEventListener("resize", reportCardBounds);
    delete document.documentElement.dataset.transparentStage;
    stage.destroy();
    host.remove();
  };
}
