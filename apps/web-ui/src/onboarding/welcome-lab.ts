import { applyOnboardingStageChoices } from "./preferences.js";
import { HiloWelcomeStage } from "./welcome-stage.js";

interface WebkitBridge {
  webkit?: {
    messageHandlers?: {
      hiloStage?: {
        postMessage: (msg: string) => void;
      };
    };
  };
}

function postNativeMessage(msg: string): void {
  const bridge = (window as unknown as WebkitBridge).webkit?.messageHandlers?.hiloStage;
  bridge?.postMessage(msg);
}

/**
 * Mounts the pure production Hilo Welcome Onboarding Stage:
 * - Speed locked to Medium, mandatory synchronized audio, automatic Dark/Light from OS system appearance.
 * - Zero debug toolbar.
 */
export function mountOnboardingLab(rootElement: HTMLElement): () => void {
  rootElement.replaceChildren();
  document.documentElement.dataset.transparentStage = "true";

  const host = document.createElement("div");
  host.style.position = "fixed";
  host.style.inset = "0";
  host.style.background = "transparent";

  let reportInteractiveBounds = () => {};

  const stage = new HiloWelcomeStage({
    onStateChange: () => requestAnimationFrame(reportInteractiveBounds),
    onCardMoved: () => reportInteractiveBounds(),
    onContinueSetup: () => {
      applyOnboardingStageChoices(document, stage.getState());
      void stage.playExitTransition().then(() => {
        postNativeMessage("close");
      });
    },
  });
  stage.mount(host);
  rootElement.append(host);

  reportInteractiveBounds = () => {
    const cardEl = stage.getOpenedCardElement();
    if (!cardEl) return;
    const cr = cardEl.getBoundingClientRect();
    if (cr.width > 300) {
      postNativeMessage(
        `rects:${Math.round(cr.left)},${Math.round(cr.top)},${Math.round(cr.width)},${Math.round(cr.height)}`,
      );
    }
  };

  const boundsPoll = window.setInterval(reportInteractiveBounds, 400);
  window.addEventListener("resize", reportInteractiveBounds);
  setTimeout(reportInteractiveBounds, 120);

  return () => {
    window.clearInterval(boundsPoll);
    window.removeEventListener("resize", reportInteractiveBounds);
    delete document.documentElement.dataset.transparentStage;
    stage.destroy();
    host.remove();
  };
}
