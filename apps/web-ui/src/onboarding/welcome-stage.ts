import type { KeymapPresetId } from "@hilo/editor-cm6";
import { AGENT_ICONS } from "../settings/agents/agent-icons.js";
import { type ThinScrollbar, attachThinScrollbar } from "../ui/thin-scrollbar.js";

export type EdgeLightSpeed = "very-slow" | "slow" | "medium";
export type ScreenDimLevel = "soft" | "medium" | "deep";
export type CardSurfaceTheme = "dark" | "light";
export type OnboardingStepId = 1 | 2 | 3 | 4;
export type OnboardingAgentId =
  | "claude-acp"
  | "codex-acp"
  | "antigravity-acp"
  | "github-copilot-cli"
  | "opencode"
  | "factory-droid"
  | "kimi-code"
  | "qwen-code"
  | "cline"
  | "grok-build"
  | "mistral-vibe"
  | "kilo"
  | "kiro"
  | "minimax-code"
  | "bob";
export type OnboardingKeymapAppId =
  | "vscode"
  | "cursor"
  | "zed"
  | "vim"
  | "jetbrains"
  | "sublime"
  | "xcode"
  | "emacs";

export interface WelcomeLogoStageState {
  readonly speed: EdgeLightSpeed;
  readonly dimLevel: ScreenDimLevel;
  readonly cardSurface: CardSurfaceTheme;
  readonly soundEnabled: boolean;
  readonly step: OnboardingStepId;
  readonly keymap: KeymapPresetId;
  readonly keymapApp: OnboardingKeymapAppId | null;
  readonly detectedAgents: readonly OnboardingAgentId[];
  readonly enabledAgents: readonly OnboardingAgentId[];
}

interface GlobalDetectedAcpWindow {
  __HILO_DETECTED_ACP_AGENTS__?: readonly string[];
}

const KNOWN_ACP_AGENT_CATALOG: ReadonlyArray<{
  readonly id: OnboardingAgentId;
  readonly name: string;
  readonly description: string;
}> = [
  {
    id: "claude-acp",
    name: "Claude Agent",
    description: "Anthropic's Claude coding agent",
  },
  {
    id: "codex-acp",
    name: "Codex",
    description: "OpenAI's coding assistant",
  },
  {
    id: "antigravity-acp",
    name: "Google Antigravity",
    description: "Google's AI coding agent",
  },
  {
    id: "github-copilot-cli",
    name: "GitHub Copilot",
    description: "GitHub's AI pair programmer",
  },
  {
    id: "opencode",
    name: "OpenCode",
    description: "Open-source coding agent",
  },
  {
    id: "factory-droid",
    name: "Factory Droid",
    description: "AI coding agent by Factory",
  },
  {
    id: "kimi-code",
    name: "Kimi Code",
    description: "Moonshot AI's coding agent",
  },
  {
    id: "qwen-code",
    name: "Qwen Code",
    description: "Alibaba's Qwen coding assistant",
  },
  {
    id: "cline",
    name: "Cline",
    description: "Autonomous coding agent CLI",
  },
  {
    id: "grok-build",
    name: "Grok Build",
    description: "xAI's coding agent and CLI",
  },
  {
    id: "mistral-vibe",
    name: "Mistral Vibe",
    description: "Mistral's coding assistant",
  },
  {
    id: "kilo",
    name: "Kilo",
    description: "Open-source coding agent",
  },
  {
    id: "kiro",
    name: "Kiro",
    description: "The Kiro coding agent",
  },
  {
    id: "minimax-code",
    name: "MiniMax Code",
    description: "MiniMax ACP coding agent",
  },
  {
    id: "bob",
    name: "IBM Bob",
    description: "IBM's AI development partner",
  },
];

const HILO_DEV_TIPS: readonly string[] = [
  "Every file edit proposed by an ACP agent stays a reviewable proposal until you approve it — nothing touches your worktree silently.",
  "Press ⌘J anytime to jump straight into the integrated terminal, or ⇧⌘E to fold away the file tree when you want pure focus.",
  "You can run multiple ACP agents side by side in separate panels and compare their proposals on the exact same codebase.",
  "A green ✓ badge is bound to your file's exact revision hash — editing even a single character immediately marks validation stale.",
  "Press ⌘2 to search across your entire workspace instantaneously, or ⌘, to adjust themes, fonts, and agents in Settings.",
  "Every external agent runs inside an OS-level sandbox by default, keeping credentials and files outside your project isolated.",
];

function readHostDetectedAcpAgents(explicit?: readonly string[]): Set<OnboardingAgentId> {
  const knownIds = new Set<string>(KNOWN_ACP_AGENT_CATALOG.map((a) => a.id));
  const raw =
    explicit ??
    (typeof window !== "undefined"
      ? (window as unknown as GlobalDetectedAcpWindow).__HILO_DETECTED_ACP_AGENTS__
      : undefined) ??
    [];
  const out = new Set<OnboardingAgentId>();
  for (const id of raw) {
    if (knownIds.has(id)) {
      out.add(id as OnboardingAgentId);
    }
  }
  return out;
}

/**
 * Official Hilo 2-piece SVG paths (original coordinates 0..268 x 0..216, centered at (134, 108)).
 * Mean separating channel axis slope = -0.4680 (-25.08 deg):
 * Unit vector pointing up-right (arriba-derecha): (+0.90571, -0.42387)
 */
const OFFICIAL_UPPER_PATH =
  "M13.7747 62.6112L145.04 1.32853C154.601 -3.04881 164 3.9225 164 14.4605V93.4146C158.49 89.1994 151.036 88.0646 144.553 91.1449L19.1225 149.671C9.56126 154.049 0 147.078 0 136.539V84.1736C0 74.9326 5.34783 66.5022 13.7747 62.6112Z";

const OFFICIAL_LOWER_PATH =
  "M254.225 153.069L122.96 214.665C113.399 219.064 104 212.057 104 201.466V126.02C109.51 129.768 116.64 130.419 122.798 127.486L248.877 68.3353C258.439 63.9356 268 70.9425 268 81.5343V131.397C268 140.685 262.652 149.159 254.225 153.069Z";

const RAIL_UX = 0.90571;
const RAIL_UY = -0.42387;

const TARGET_CARD_W = 840;
const TARGET_CARD_H = 530;
const INITIAL_CARD_W = 112;
const INITIAL_CARD_H = 92;

const BASE_LOGO_SCALE = 152 / 268;

function clamp01(v: number): number {
  return Math.max(0, Math.min(1, v));
}

function magneticAcceleratingSnap(elapsedSec: number, durationSec: number): number {
  if (elapsedSec <= 0) return 1;
  const tCross = durationSec * 0.76;
  const gamma = 2.8;

  if (elapsedSec <= tCross) {
    const u = elapsedSec / tCross;
    return 1 - u ** gamma;
  }

  const dt = elapsedSec - tCross;
  const vCross = -gamma / tCross;
  const zeta = 0.68;
  const sqrtTerm = Math.sqrt(1 - zeta * zeta);
  const peakFactor = Math.exp(-(zeta / sqrtTerm) * Math.atan(sqrtTerm / zeta));
  const targetOvershoot = 0.086;
  const w0 = (Math.abs(vCross) * peakFactor) / targetOvershoot;
  const wd = w0 * sqrtTerm;

  const val = (vCross / wd) * Math.exp(-zeta * w0 * dt) * Math.sin(wd * dt);
  return Math.abs(val) < 0.0004 && dt > durationSec * 0.22 ? 0 : val;
}

function easeOutQuint(p: number): number {
  const c = clamp01(p);
  return 1 - (1 - c) ** 5;
}

function easeInOutCubic(p: number): number {
  const c = clamp01(p);
  return c < 0.5 ? 4 * c * c * c : 1 - (-2 * c + 2) ** 3 / 2;
}

function easeInOutSine(p: number): number {
  const c = clamp01(p);
  return -(Math.cos(Math.PI * c) - 1) / 2;
}

const SOUND_DIM_URL = "/sounds/onboarding-01-dim.mp3";
const SOUND_SNAP_URL = "/sounds/onboarding-02-snap.mp3";

function detectSystemCardSurface(): CardSurfaceTheme {
  if (
    typeof window !== "undefined" &&
    window.matchMedia?.("(prefers-color-scheme: light)").matches === true
  ) {
    return "light";
  }
  return "dark";
}

interface ActiveSource {
  readonly source: AudioBufferSourceNode;
  readonly gain: GainNode;
}

/**
 * Hardware-clock Web Audio scheduler for sample-accurate synchronization (< 0.05ms jitter)
 * between visual choreography timestamps and mastered ElevenLabs audio cues.
 */
class WelcomeSampleAudioEngine {
  private ctx: AudioContext | null = null;
  private dimBuffer: AudioBuffer | null = null;
  private snapBuffer: AudioBuffer | null = null;
  private preloadPromise: Promise<void> | null = null;
  private active: ActiveSource[] = [];
  private fallbackTimers: number[] = [];
  private fallbackEls: HTMLAudioElement[] = [];

  private ensureContext(): AudioContext | null {
    if (typeof window === "undefined" || typeof fetch !== "function") return null;
    const Ctor =
      window.AudioContext ??
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctor) return null;
    this.ctx ??= new Ctor();
    if (this.ctx.state === "suspended") {
      void this.ctx.resume().catch(() => undefined);
    }
    return this.ctx;
  }

  preload(): Promise<void> {
    if (this.preloadPromise) return this.preloadPromise;
    const ctx = this.ensureContext();
    if (!ctx) return Promise.resolve();

    const loadOne = async (url: string): Promise<AudioBuffer | null> => {
      try {
        const res = await fetch(url);
        if (!res.ok) return null;
        const arr = await res.arrayBuffer();
        return await ctx.decodeAudioData(arr);
      } catch {
        return null;
      }
    };

    this.preloadPromise = Promise.all([loadOne(SOUND_DIM_URL), loadOne(SOUND_SNAP_URL)]).then(
      ([dim, snap]) => {
        this.dimBuffer = dim;
        this.snapBuffer = snap;
      },
    );
    return this.preloadPromise;
  }

  stopAll(): void {
    for (const timer of this.fallbackTimers) window.clearTimeout(timer);
    this.fallbackTimers = [];
    for (const el of this.fallbackEls) {
      try {
        el.pause();
        el.currentTime = 0;
      } catch {
        // Ignore
      }
    }
    this.fallbackEls = [];

    const ctx = this.ctx;
    if (!ctx) return;
    const now = ctx.currentTime;
    for (const item of this.active) {
      try {
        item.gain.gain.cancelScheduledValues(now);
        item.gain.gain.setValueAtTime(item.gain.gain.value, now);
        item.gain.gain.linearRampToValueAtTime(0.0001, now + 0.02);
        item.source.stop(now + 0.025);
      } catch {
        // Already stopped
      }
    }
    this.active = [];
  }

  /**
   * Schedules Sound 1 (dimming) and Sound 2 (logo crossing + overshoot snap) locked to `stageStartPerfMs`.
   * If called slightly after `stageStartPerfMs` (e.g. 20ms preload on initial boot), compensates exact offset!
   */
  scheduleFromStageTimeline(
    stageStartPerfMs: number,
    snapTriggerDelaySec: number,
    includeDimSound: boolean,
  ): void {
    const ctx = this.ensureContext();
    if (!ctx) return;
    this.stopAll();

    const fire = () => {
      if (ctx.state === "suspended") {
        void ctx.resume().catch(() => undefined);
      }
      const elapsedSec = Math.max(0, (performance.now() - stageStartPerfMs) / 1000);

      // If WebAudio is still suspended before first user gesture, play via HTMLAudioElement fallback
      if (ctx.state !== "running" && typeof Audio === "function") {
        if (includeDimSound && elapsedSec < 5.5) {
          const dimAudio = new Audio(SOUND_DIM_URL);
          dimAudio.volume = 0.92;
          dimAudio.currentTime = elapsedSec;
          this.fallbackEls.push(dimAudio);
          void dimAudio.play().catch(() => undefined);
        }
        const snapRemainingMs = Math.max(0, (snapTriggerDelaySec - elapsedSec) * 1000);
        const snapTimer = window.setTimeout(() => {
          const snapAudio = new Audio(SOUND_SNAP_URL);
          snapAudio.volume = 0.88;
          this.fallbackEls.push(snapAudio);
          void snapAudio.play().catch(() => undefined);
        }, snapRemainingMs);
        this.fallbackTimers.push(snapTimer);
        return;
      }

      const now = ctx.currentTime;

      if (includeDimSound && this.dimBuffer && elapsedSec < this.dimBuffer.duration - 0.05) {
        this.playBuffer(ctx, this.dimBuffer, now, elapsedSec, 0.92);
      }

      if (this.snapBuffer) {
        const remainingToSnap = snapTriggerDelaySec - elapsedSec;
        if (remainingToSnap >= 0) {
          this.playBuffer(ctx, this.snapBuffer, now + remainingToSnap, 0, 0.56);
        } else if (-remainingToSnap < this.snapBuffer.duration - 0.05) {
          this.playBuffer(ctx, this.snapBuffer, now, -remainingToSnap, 0.56);
        }
      }
    };

    if (this.dimBuffer || this.snapBuffer) {
      fire();
    } else {
      void this.preload().then(fire);
    }
  }

  private playBuffer(
    ctx: AudioContext,
    buffer: AudioBuffer,
    when: number,
    offset: number,
    volume: number,
  ): void {
    const source = ctx.createBufferSource();
    const gain = ctx.createGain();
    source.buffer = buffer;
    gain.gain.setValueAtTime(volume, when);
    source.connect(gain);
    gain.connect(ctx.destination);
    source.start(when, offset);
    const entry: ActiveSource = { source, gain };
    this.active.push(entry);
    source.onended = () => {
      this.active = this.active.filter((x) => x !== entry);
    };
  }
}

export class HiloWelcomeStage {
  private rootEl: HTMLElement | null = null;
  private dimmerEl: HTMLElement | null = null;
  private dimmerBottomEl: HTMLElement | null = null;
  private dimmerFullEl: HTMLElement | null = null;
  private cardEl: HTMLElement | null = null;
  private leftInnerCardEl: HTMLElement | null = null;
  private clipStageEl: HTMLElement | null = null;

  private logoTransformGroupEl: SVGGElement | null = null;
  private upperPortalEl: SVGGElement | null = null;
  private lowerPortalEl: SVGGElement | null = null;
  private upperMoveEl: SVGGElement | null = null;
  private lowerMoveEl: SVGGElement | null = null;

  private upperFillEl: SVGPathElement | null = null;
  private lowerFillEl: SVGPathElement | null = null;
  private upperTrailEl: SVGPathElement | null = null;
  private lowerTrailEl: SVGPathElement | null = null;
  private upperSnakeHeadEl: SVGPathElement | null = null;
  private lowerSnakeHeadEl: SVGPathElement | null = null;

  private acpEmblemGroupEl: SVGGElement | null = null;
  private activeEmblemAgentId: OnboardingAgentId | null = null;
  private acpEmblemHistory: OnboardingAgentId[] = [];
  private acpEmblemStartPerfMs: number | null = null;
  private acpEmblemFadeOutHiloStartMs: number | null = null;
  private hiloResnakeStartPerfMs: number | null = null;
  private acpEmblemUnitScale = 1;
  private acpEmblemCenterX = 0;
  private acpEmblemCenterY = 0;
  private acpEmblemPairs: Array<{
    trailEl: SVGGeometryElement;
    headEl: SVGGeometryElement;
  }> = [];

  private introFinished = false;
  private dragOffsetX = 0;
  private dragOffsetY = 0;
  private activeDrag: {
    pointerId: number;
    startClientX: number;
    startClientY: number;
    originOffsetX: number;
    originOffsetY: number;
  } | null = null;

  private rafId: number | undefined;
  private stageStartPerfMs = 0;
  private logoStartPerfMs = 0;

  private speed: EdgeLightSpeed = "medium";
  private dimLevel: ScreenDimLevel = "medium";
  private cardSurface: CardSurfaceTheme = detectSystemCardSurface();
  private userOverrodeSurface = false;
  private stopSystemThemeWatch: (() => void) | null = null;
  private soundEnabled = true;
  private step: OnboardingStepId = 1;
  private keymap: KeymapPresetId = "VsCode";
  private keymapApp: OnboardingKeymapAppId | null = null;
  private detectedAgents: Set<OnboardingAgentId>;
  private enabledAgents: Set<OnboardingAgentId>;
  private thinScrollbars: ThinScrollbar[] = [];
  private refreshScrollShadowsFns: Array<() => void> = [];

  private readonly audio = new WelcomeSampleAudioEngine();
  private textAnimStartMs: number | null = null;

  private stepPanes: Map<OnboardingStepId, HTMLElement> = new Map();
  private headingEl: HTMLElement | null = null;
  private bodyParaEl: HTMLElement | null = null;
  private footerEl: HTMLElement | null = null;
  private rightTipWrapEl: HTMLElement | null = null;
  private rightTipInnerEl: HTMLElement | null = null;
  private rightTipQuoteEl: HTMLElement | null = null;
  private currentTipIndex = 0;
  private lastTipSwitchPerfMs = 0;
  private tipSwapTimeoutId: number | undefined;
  private syncStepsUi: (() => void) | null = null;

  private readonly onGetStarted: (() => void) | undefined;
  private readonly onContinueSetup: (() => void) | undefined;
  private readonly onStateChange: ((state: WelcomeLogoStageState) => void) | undefined;
  private readonly onCardMoved: (() => void) | undefined;
  private readonly deferAutoStart: boolean;

  constructor(
    options: {
      detectedAcpAgents?: readonly string[];
      deferAutoStart?: boolean;
      onStateChange?: (state: WelcomeLogoStageState) => void;
      onGetStarted?: () => void;
      onContinueSetup?: () => void;
      onCardMoved?: () => void;
    } = {},
  ) {
    this.detectedAgents = readHostDetectedAcpAgents(options.detectedAcpAgents);
    // Every ACP detected on this computer is enabled (`Set`) by default!
    this.enabledAgents = new Set(this.detectedAgents);
    this.deferAutoStart = options.deferAutoStart === true;
    this.onStateChange = options.onStateChange;
    this.onGetStarted = options.onGetStarted;
    this.onContinueSetup = options.onContinueSetup;
    this.onCardMoved = options.onCardMoved;
  }

  /** Updates detected ACP agents dynamically (e.g. after async Tauri host inspection). */
  setDetectedAcpAgents(agentIds: readonly string[]): void {
    this.detectedAgents = readHostDetectedAcpAgents(agentIds);
    this.enabledAgents = new Set(this.detectedAgents);
    if (this.leftInnerCardEl) {
      this.leftInnerCardEl.replaceChildren();
      this.populateWelcomeCard(this.leftInnerCardEl);
      for (const [id, pane] of this.stepPanes) {
        pane.dataset.active = String(id === this.step);
      }
      if (this.textAnimStartMs !== null) {
        this.applySmoothTextFade(5);
      }
    }
    this.notify();
  }

  /** Plays a smooth 280ms monochrome exit fade when entering Hilo. */
  playExitTransition(): Promise<void> {
    this.audio.stopAll();
    const root = this.rootEl;
    if (!root) return Promise.resolve();
    root.dataset.exiting = "true";
    return new Promise((resolve) => {
      window.setTimeout(resolve, 290);
    });
  }

  getState(): WelcomeLogoStageState {
    return {
      speed: this.speed,
      dimLevel: this.dimLevel,
      cardSurface: this.cardSurface,
      soundEnabled: this.soundEnabled,
      step: this.step,
      keymap: this.keymap,
      keymapApp: this.keymapApp,
      detectedAgents: Array.from(this.detectedAgents),
      enabledAgents: Array.from(this.enabledAgents),
    };
  }

  mount(parent: HTMLElement): HTMLElement {
    this.destroy();

    const root = document.createElement("section");
    root.className = "hilo-edge-stage";
    root.setAttribute("aria-hidden", "true");

    const dimmer = document.createElement("div");
    dimmer.className = "hilo-screen-dimmer";
    const dimmerBottom = document.createElement("div");
    dimmerBottom.className = "hilo-dimmer-bottom-bloom";
    const dimmerFull = document.createElement("div");
    dimmerFull.className = "hilo-dimmer-full-fill";
    dimmer.append(dimmerBottom, dimmerFull);

    const centerStage = document.createElement("div");
    centerStage.className = "hilo-center-logo-stage";

    const card = document.createElement("div");
    card.className = "hilo-opened-card";

    const leftInnerCard = document.createElement("div");
    leftInnerCard.className = "hilo-left-inner-card";
    this.populateWelcomeCard(leftInnerCard);

    const rightTipEl = this.createRightEditorialTip();
    card.append(leftInnerCard, rightTipEl);

    const clipStage = document.createElement("div");
    clipStage.className = "hilo-card-clip-stage";

    const svg = this.createRetinaCardSvg();
    clipStage.append(svg);
    centerStage.append(card, clipStage);

    root.append(dimmer, centerStage);
    parent.append(root);

    this.rootEl = root;
    this.dimmerEl = dimmer;
    this.dimmerBottomEl = dimmerBottom;
    this.dimmerFullEl = dimmerFull;
    this.cardEl = card;
    this.leftInnerCardEl = leftInnerCard;
    this.clipStageEl = clipStage;

    this.attachTopBarDragHandlers(card);
    window.addEventListener("keydown", this.handleKeyDown);

    const media = window.matchMedia?.("(prefers-color-scheme: light)");
    if (media) {
      const onMediaChange = (ev: MediaQueryListEvent) => {
        if (!this.userOverrodeSurface) {
          this.cardSurface = ev.matches ? "light" : "dark";
          this.applyAttributes();
          this.syncStepsUi?.();
          this.notify();
        }
      };
      media.addEventListener?.("change", onMediaChange);
      this.stopSystemThemeWatch = () => media.removeEventListener?.("change", onMediaChange);
    }

    this.applyAttributes();
    if (this.deferAutoStart) {
      this.resetWelcomeCopy();
      if (this.dimmerBottomEl) this.dimmerBottomEl.style.opacity = "0";
      if (this.dimmerFullEl) this.dimmerFullEl.style.opacity = "0";
      if (this.cardEl) this.cardEl.style.opacity = "0";
      if (this.leftInnerCardEl) this.leftInnerCardEl.style.opacity = "0";
      this.stageStartPerfMs = performance.now() + 60_000;
      this.logoStartPerfMs = performance.now() + 70_000;
    } else {
      this.replayAll();
    }

    const tick = (ts: number) => {
      this.updateChoreography(ts);
      this.rafId = requestAnimationFrame(tick);
    };
    this.rafId = requestAnimationFrame(tick);

    this.notify();
    return root;
  }

  // Visual darkening completes at ~4.88s while Sound 1 (6.19s) is still softly fading out,
  // so the logo emerges immediately and Sound 2 fires at ~5.39s (~0.8s BEFORE Sound 1 ends)!
  private static readonly DIM_FADE_SEC = 4.88;
  private static readonly PAUSE_AFTER_DIM_SEC = 0.0;

  getOpenedCardElement(): HTMLElement | null {
    return this.cardEl;
  }

  replayWelcomeCopyOnly(): void {
    this.textAnimStartMs = performance.now();
  }

  goToStep(targetStep: OnboardingStepId, fastForwardIntro = false): void {
    if (fastForwardIntro) {
      this.audio.stopAll();
      const now = performance.now();
      this.logoStartPerfMs = now - 20_000;
      this.stageStartPerfMs = now - 30_000;
      this.textAnimStartMs = now - 5_000;
      this.lastTipSwitchPerfMs = now;
      this.introFinished = true;
      this.applySmoothTextFade(5);
    }
    this.step = targetStep;
    if (targetStep !== 4) {
      this.acpEmblemHistory = [];
      if (this.activeEmblemAgentId !== null) {
        this.clearAcpWireframeEmblem();
      }
    }
    for (const [id, pane] of this.stepPanes) {
      pane.dataset.active = String(id === targetStep);
    }
    this.syncStepsUi?.();
    if (targetStep === 3 || targetStep === 4) {
      requestAnimationFrame(() => {
        for (const fn of this.refreshScrollShadowsFns) fn();
        for (const sb of this.thinScrollbars) sb.update();
      });
    }
    this.notify();
  }

  /** Switches Dark / Light live in place without restarting the intro choreography! */
  setCardSurfaceLive(surface: CardSurfaceTheme): void {
    this.userOverrodeSurface = true;
    this.cardSurface = surface;
    this.applyAttributes();
    this.syncStepsUi?.();
    this.notify();
  }

  private readonly handleKeyDown = (ev: KeyboardEvent): void => {
    if (ev.key === "Enter" && !ev.metaKey && !ev.ctrlKey && !ev.altKey) {
      if (this.textAnimStartMs === null) return;
      ev.preventDefault();
      if (this.step === 1) {
        this.goToStep(2);
        this.onGetStarted?.();
      } else if (this.step === 2) {
        this.goToStep(3);
      } else if (this.step === 3) {
        if (this.keymapApp !== null) {
          this.goToStep(4);
        }
      } else {
        this.onContinueSetup?.();
      }
    }
  };

  private attachTopBarDragHandlers(card: HTMLElement): void {
    const TOP_DRAG_BAND_PX = 56;

    card.addEventListener("pointerdown", (ev: PointerEvent) => {
      if (!this.introFinished || ev.button !== 0) return;
      const target = ev.target as HTMLElement | null;
      if (target?.closest("button, a, input, kbd, .hilo-grouped-card-shell")) return;

      const rect = card.getBoundingClientRect();
      if (ev.clientY - rect.top > TOP_DRAG_BAND_PX) return;

      ev.preventDefault();
      this.activeDrag = {
        pointerId: ev.pointerId,
        startClientX: ev.clientX,
        startClientY: ev.clientY,
        originOffsetX: this.dragOffsetX,
        originOffsetY: this.dragOffsetY,
      };
      card.setPointerCapture?.(ev.pointerId);
    });

    card.addEventListener("pointermove", (ev: PointerEvent) => {
      if (!this.activeDrag || ev.pointerId !== this.activeDrag.pointerId) return;
      const rawX = this.activeDrag.originOffsetX + (ev.clientX - this.activeDrag.startClientX);
      const rawY = this.activeDrag.originOffsetY + (ev.clientY - this.activeDrag.startClientY);

      const maxX = Math.max(0, window.innerWidth / 2 - 120);
      const maxY = Math.max(0, window.innerHeight / 2 - 90);
      this.dragOffsetX = Math.max(-maxX, Math.min(maxX, rawX));
      this.dragOffsetY = Math.max(-maxY, Math.min(maxY, rawY));
      this.applyCardDragOffset();
      this.onCardMoved?.();
    });

    const endDrag = (ev: PointerEvent) => {
      if (!this.activeDrag || ev.pointerId !== this.activeDrag.pointerId) return;
      this.activeDrag = null;
      card.releasePointerCapture?.(ev.pointerId);
      this.onCardMoved?.();
    };

    card.addEventListener("pointerup", endDrag);
    card.addEventListener("pointercancel", endDrag);
  }

  private applyCardDragOffset(): void {
    const xform = `translate3d(calc(-50% + ${this.dragOffsetX.toFixed(1)}px), calc(-50% + ${this.dragOffsetY.toFixed(1)}px), 0)`;
    if (this.cardEl) this.cardEl.style.transform = xform;
    if (this.clipStageEl) this.clipStageEl.style.transform = xform;
  }

  private resetCardDragOffset(): void {
    this.activeDrag = null;
    this.dragOffsetX = 0;
    this.dragOffsetY = 0;
    this.introFinished = false;
    this.applyCardDragOffset();
    this.onCardMoved?.();
  }

  private resetWelcomeCopy(): void {
    this.textAnimStartMs = null;
    this.lastTipSwitchPerfMs = 0;
    this.hiloResnakeStartPerfMs = null;
    this.step = 1;
    this.acpEmblemHistory = [];
    this.resetCardDragOffset();
    this.clearAcpWireframeEmblem(false);
    for (const [id, pane] of this.stepPanes) {
      pane.dataset.active = String(id === 1);
    }
    this.applySmoothTextFade(-1);
  }

  private showAcpWireframeEmblem(agentId: OnboardingAgentId): void {
    const svgMarkup = AGENT_ICONS[agentId];
    const group = this.acpEmblemGroupEl;
    if (!svgMarkup || !group) return;

    const parser = new DOMParser();
    const doc = parser.parseFromString(svgMarkup, "image/svg+xml");
    const parsedSvg = doc.querySelector("svg");
    if (!parsedSvg) return;

    const vbRaw = (parsedSvg.getAttribute("viewBox") ?? "0 0 24 24")
      .trim()
      .split(/[\s,]+/)
      .map((n) => Number.parseFloat(n));
    const minX = vbRaw[0] ?? 0;
    const minY = vbRaw[1] ?? 0;
    const vbW = vbRaw[2] && vbRaw[2] > 0 ? vbRaw[2] : 24;
    const vbH = vbRaw[3] && vbRaw[3] > 0 ? vbRaw[3] : 24;

    this.acpEmblemCenterX = minX + vbW / 2;
    this.acpEmblemCenterY = minY + vbH / 2;
    // Target ~412px architectural top-right scale matching Hilo's 3.1x wireframe
    this.acpEmblemUnitScale = 412 / Math.max(vbW, vbH);

    group.replaceChildren();
    this.acpEmblemPairs = [];

    const ns = "http://www.w3.org/2000/svg";
    const geomAttrs = ["d", "cx", "cy", "r", "rx", "ry", "x", "y", "width", "height", "points"];
    const shapes = parsedSvg.querySelectorAll("path, circle, rect, polygon, polyline, ellipse");

    for (const shape of Array.from(shapes)) {
      const tag = shape.tagName.toLowerCase();
      const trailEl = document.createElementNS(ns, tag) as SVGGeometryElement;
      const headEl = document.createElementNS(ns, tag) as SVGGeometryElement;

      for (const attr of geomAttrs) {
        const val = shape.getAttribute(attr);
        if (val !== null) {
          trailEl.setAttribute(attr, val);
          headEl.setAttribute(attr, val);
        }
      }

      for (const strokeEl of [trailEl, headEl]) {
        strokeEl.setAttribute("pathLength", "1");
        strokeEl.setAttribute("fill", "none");
        strokeEl.setAttribute("stroke-linecap", "round");
        strokeEl.setAttribute("stroke-linejoin", "round");
        strokeEl.setAttribute("stroke-opacity", "0");
      }

      group.append(trailEl, headEl);
      this.acpEmblemPairs.push({ trailEl, headEl });
    }

    const now = performance.now();
    if (this.activeEmblemAgentId === null) {
      this.acpEmblemFadeOutHiloStartMs = now;
    }
    this.activeEmblemAgentId = agentId;
    this.acpEmblemStartPerfMs = now;
  }

  private clearAcpWireframeEmblem(reanimateHiloSnake = true): void {
    this.activeEmblemAgentId = null;
    this.acpEmblemStartPerfMs = null;
    this.acpEmblemFadeOutHiloStartMs = null;
    this.acpEmblemPairs = [];
    this.acpEmblemGroupEl?.replaceChildren();
    if (this.logoTransformGroupEl) {
      this.logoTransformGroupEl.style.opacity = "1";
    }
    // Re-draw ONLY the stationary top-right Hilo snake strokes — NEVER rewind `logoStartPerfMs`,
    // so the left inner card never moves a single pixel!
    this.hiloResnakeStartPerfMs = reanimateHiloSnake ? performance.now() : null;
  }

  private createRightEditorialTip(): HTMLElement {
    const wrap = document.createElement("aside");
    wrap.className = "hilo-right-editorial-tip";

    const inner = document.createElement("div");
    inner.className = "hilo-right-tip-inner";

    const quote = document.createElement("p");
    quote.className = "hilo-right-tip-quote";

    const initial = HILO_DEV_TIPS[0];
    if (initial) {
      quote.textContent = `\u201C${initial}\u201D`;
    }

    inner.append(quote);
    wrap.append(inner);

    this.rightTipWrapEl = wrap;
    this.rightTipInnerEl = inner;
    this.rightTipQuoteEl = quote;
    this.currentTipIndex = 0;
    wrap.style.opacity = "0";
    return wrap;
  }

  private advanceEditorialTip(): void {
    const inner = this.rightTipInnerEl;
    const quoteEl = this.rightTipQuoteEl;
    if (!inner || !quoteEl || HILO_DEV_TIPS.length === 0) return;

    const nextIdx = (this.currentTipIndex + 1) % HILO_DEV_TIPS.length;
    if (nextIdx === this.currentTipIndex) return;
    this.currentTipIndex = nextIdx;
    const tip = HILO_DEV_TIPS[nextIdx];
    if (!tip) return;

    if (this.tipSwapTimeoutId !== undefined) {
      window.clearTimeout(this.tipSwapTimeoutId);
    }
    inner.style.opacity = "0";
    this.tipSwapTimeoutId = window.setTimeout(() => {
      quoteEl.textContent = `\u201C${tip}\u201D`;
      inner.style.opacity = "1";
    }, 780);
  }

  private createEnterButton(label: string, onClick: () => void): HTMLButtonElement {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "hilo-welcome-start-btn";
    const btnLabel = document.createElement("span");
    btnLabel.textContent = label;

    const kbd = document.createElement("kbd");
    kbd.className = "hilo-welcome-enter-kbd";

    const ns = "http://www.w3.org/2000/svg";
    const enterIcon = document.createElementNS(ns, "svg");
    enterIcon.setAttribute("viewBox", "0 0 24 24");
    enterIcon.setAttribute("fill", "none");
    enterIcon.setAttribute("aria-hidden", "true");
    enterIcon.classList.add("hilo-welcome-enter-icon");

    const stem = document.createElementNS(ns, "path");
    stem.setAttribute("d", "M20 5v6a4 4 0 0 1-4 4H4");
    stem.setAttribute("stroke", "currentColor");
    stem.setAttribute("stroke-width", "2.2");
    stem.setAttribute("stroke-linecap", "round");
    stem.setAttribute("stroke-linejoin", "round");

    const head = document.createElementNS(ns, "polyline");
    head.setAttribute("points", "9 10 4 15 9 20");
    head.setAttribute("stroke", "currentColor");
    head.setAttribute("stroke-width", "2.2");
    head.setAttribute("stroke-linecap", "round");
    head.setAttribute("stroke-linejoin", "round");

    enterIcon.append(stem, head);
    kbd.append(enterIcon);

    btn.append(btnLabel, kbd);
    btn.addEventListener("click", onClick);
    return btn;
  }

  private createStepShell(options: {
    counterText: string;
    stepName: string;
    titleText: string;
    subtitleText: string;
    prevStep: OnboardingStepId;
    ctaLabel?: string;
    onCta?: () => void;
    bodyEl: HTMLElement;
    fillBody?: boolean;
  }): { pane: HTMLElement; ctaBtn: HTMLButtonElement | null } {
    const pane = document.createElement("div");
    pane.className = "hilo-step-pane";
    pane.dataset.active = "false";
    if (options.fillBody) {
      pane.dataset.fillBody = "true";
    }
    if (!options.ctaLabel) {
      pane.dataset.noFooter = "true";
    }

    const topbar = document.createElement("div");
    topbar.className = "hilo-s2-topbar";
    const backBtn = document.createElement("button");
    backBtn.type = "button";
    backBtn.className = "hilo-s2-back-btn";
    backBtn.setAttribute("aria-label", "Back");

    const ns = "http://www.w3.org/2000/svg";
    const arrowSvg = document.createElementNS(ns, "svg");
    arrowSvg.setAttribute("viewBox", "0 0 24 24");
    arrowSvg.setAttribute("fill", "none");
    arrowSvg.setAttribute("aria-hidden", "true");
    arrowSvg.classList.add("hilo-s2-back-icon");

    const arrowLine = document.createElementNS(ns, "path");
    arrowLine.setAttribute("d", "M19 12H5");
    arrowLine.setAttribute("stroke", "currentColor");
    arrowLine.setAttribute("stroke-width", "2.05");
    arrowLine.setAttribute("stroke-linecap", "round");

    const arrowHead = document.createElementNS(ns, "path");
    arrowHead.setAttribute("d", "M11 18l-6-6 6-6");
    arrowHead.setAttribute("stroke", "currentColor");
    arrowHead.setAttribute("stroke-width", "2.05");
    arrowHead.setAttribute("stroke-linecap", "round");
    arrowHead.setAttribute("stroke-linejoin", "round");

    arrowSvg.append(arrowLine, arrowHead);
    backBtn.append(arrowSvg);
    backBtn.addEventListener("click", () => this.goToStep(options.prevStep));

    const meta = document.createElement("div");
    meta.className = "hilo-s2-step-meta";
    const counter = document.createElement("span");
    counter.className = "hilo-s2-counter";
    counter.textContent = options.counterText;
    const stepNameEl = document.createElement("span");
    stepNameEl.className = "hilo-s2-step-name";
    stepNameEl.textContent = options.stepName;
    meta.append(counter, stepNameEl);

    topbar.append(backBtn, meta);

    const main = document.createElement("div");
    main.className = "hilo-s2-main";

    const header = document.createElement("div");
    header.className = "hilo-s2-header";
    const title = document.createElement("h2");
    title.className = "hilo-s2-title";
    title.textContent = options.titleText;
    const sub = document.createElement("p");
    sub.className = "hilo-s2-subtitle";
    sub.textContent = options.subtitleText;
    header.append(title, sub);

    main.append(header, options.bodyEl);

    if (options.ctaLabel && options.onCta) {
      const footer = document.createElement("div");
      footer.className = "hilo-step-footer";
      const ctaBtn = this.createEnterButton(options.ctaLabel, options.onCta);
      footer.append(ctaBtn);
      pane.append(topbar, main, footer);
      return { pane, ctaBtn };
    }

    pane.append(topbar, main);
    return { pane, ctaBtn: null };
  }

  private createGroupedScrollShell(): {
    shellEl: HTMLDivElement;
    scrollEl: HTMLDivElement;
  } {
    const shellEl = document.createElement("div");
    shellEl.className = "hilo-grouped-card-shell";

    const topShadow = document.createElement("div");
    topShadow.className = "hilo-scroll-shadow hilo-scroll-shadow-top";
    topShadow.dataset.visible = "false";

    const bottomShadow = document.createElement("div");
    bottomShadow.className = "hilo-scroll-shadow hilo-scroll-shadow-bottom";
    bottomShadow.dataset.visible = "true";

    const scrollEl = document.createElement("div");
    scrollEl.className = "hilo-grouped-scroll";

    const syncScrollShadows = () => {
      const topActive = scrollEl.scrollTop > 3;
      const bottomActive = scrollEl.scrollTop + scrollEl.clientHeight < scrollEl.scrollHeight - 3;
      topShadow.dataset.visible = String(topActive);
      bottomShadow.dataset.visible = String(bottomActive);
    };
    this.refreshScrollShadowsFns.push(syncScrollShadows);
    scrollEl.addEventListener("scroll", syncScrollShadows, { passive: true });

    shellEl.append(topShadow, scrollEl, bottomShadow);
    this.thinScrollbars.push(attachThinScrollbar(shellEl, scrollEl, "y"));
    return { shellEl, scrollEl };
  }

  private populateWelcomeCard(container: HTMLElement): void {
    this.stepPanes.clear();
    this.refreshScrollShadowsFns = [];
    for (const sb of this.thinScrollbars) sb.destroy();
    this.thinScrollbars = [];

    // ---------------- P1: WELCOME ----------------
    const step1 = document.createElement("div");
    step1.className = "hilo-step-pane";
    step1.dataset.active = "true";

    const copy = document.createElement("div");
    copy.className = "hilo-welcome-copy";

    const heading = document.createElement("h1");
    heading.className = "hilo-welcome-heading";
    heading.textContent = "Welcome to Hilo.";

    const body = document.createElement("p");
    body.className = "hilo-welcome-body";
    body.textContent =
      "A calm workspace to build with agents — every change verified and under your command.";

    copy.append(heading, body);

    const footer = document.createElement("div");
    footer.className = "hilo-welcome-footer";

    const startBtn = this.createEnterButton("Get started", () => {
      this.goToStep(2);
      this.onGetStarted?.();
    });

    footer.append(startBtn);
    step1.append(copy, footer);

    // ---------------- P2: APPEARANCE ONLY (01 / 04) ----------------
    const themeGrid = document.createElement("div");
    themeGrid.className = "hilo-theme-cards-grid";

    const themeTiles: Array<{
      id: CardSurfaceTheme;
      btn: HTMLButtonElement;
      stateEl: HTMLSpanElement;
    }> = (
      [
        { id: "dark", label: "Dark", miniClass: "is-dark" },
        { id: "light", label: "Light", miniClass: "is-light" },
      ] as const
    ).map((opt) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hilo-theme-tile";

      const mini = document.createElement("div");
      mini.className = `hilo-theme-mini ${opt.miniClass}`;
      const linesTop = document.createElement("div");
      linesTop.className = "hilo-mini-lines";
      const l1 = document.createElement("div");
      l1.className = "hilo-mini-line strong";
      const l2 = document.createElement("div");
      l2.className = "hilo-mini-line";
      l2.style.width = "82%";
      const l3 = document.createElement("div");
      l3.className = "hilo-mini-line";
      l3.style.width = "64%";
      linesTop.append(l1, l2, l3);

      const lBottom = document.createElement("div");
      lBottom.className = "hilo-mini-line";
      lBottom.style.width = "38%";
      mini.append(linesTop, lBottom);

      const labelRow = document.createElement("div");
      labelRow.className = "hilo-theme-tile-label";
      const nameSpan = document.createElement("span");
      nameSpan.textContent = opt.label;
      const stateSpan = document.createElement("span");
      stateSpan.style.fontSize = "11px";
      stateSpan.style.opacity = "0.62";
      labelRow.append(nameSpan, stateSpan);

      btn.append(mini, labelRow);
      btn.addEventListener("click", () => this.setCardSurfaceLive(opt.id));
      themeGrid.append(btn);
      return { id: opt.id, btn, stateEl: stateSpan };
    });

    const { pane: step2 } = this.createStepShell({
      counterText: "1/3",
      stepName: "Appearance",
      titleText: "Choose your look.",
      subtitleText: "Switch anytime in Settings.",
      prevStep: 1,
      ctaLabel: "Continue",
      onCta: () => this.goToStep(3),
      bodyEl: themeGrid,
    });

    // ---------------- P3: KEYMAP SCROLLABLE UNIFIED CARD (2/3) ----------------
    const { shellEl: keymapCardShell, scrollEl: keymapScroll } = this.createGroupedScrollShell();

    const keymapCatalog: ReadonlyArray<{
      readonly appId: OnboardingKeymapAppId;
      readonly preset: KeymapPresetId;
      readonly title: string;
      readonly subtitle: string;
    }> = [
      {
        appId: "vscode",
        preset: "VsCode",
        title: "VS Code",
        subtitle: "Standard macOS editor shortcuts",
      },
      {
        appId: "cursor",
        preset: "VsCode",
        title: "Cursor",
        subtitle: "AI-native VS Code shortcuts",
      },
      {
        appId: "zed",
        preset: "VsCode",
        title: "Zed",
        subtitle: "Fast minimalist editor bindings",
      },
      {
        appId: "vim",
        preset: "Vim",
        title: "Vim",
        subtitle: "Modal editing and keyboard motions",
      },
      {
        appId: "jetbrains",
        preset: "JetBrains",
        title: "JetBrains",
        subtitle: "IntelliJ & WebStorm shortcuts",
      },
      {
        appId: "sublime",
        preset: "VsCode",
        title: "Sublime Text",
        subtitle: "Classic multi-cursor shortcuts",
      },
      {
        appId: "xcode",
        preset: "VsCode",
        title: "Xcode",
        subtitle: "Apple native IDE bindings",
      },
      {
        appId: "emacs",
        preset: "VsCode",
        title: "Emacs",
        subtitle: "Chorded buffer & navigation keys",
      },
    ];

    const keymapRows: Array<{
      appId: OnboardingKeymapAppId;
      rowEl: HTMLDivElement;
      setBtn: HTMLButtonElement;
    }> = keymapCatalog.map((opt) => {
      const rowEl = document.createElement("div");
      rowEl.className = "hilo-grouped-row";

      const left = document.createElement("div");
      left.className = "hilo-opt-left";
      const titleEl = document.createElement("span");
      titleEl.className = "hilo-opt-title";
      titleEl.textContent = opt.title;
      const subEl = document.createElement("span");
      subEl.className = "hilo-opt-sub";
      subEl.textContent = opt.subtitle;
      left.append(titleEl, subEl);

      const setBtn = document.createElement("button");
      setBtn.type = "button";
      setBtn.className = "hilo-set-btn";
      setBtn.textContent = "Set";

      const chooseAndAdvance = () => {
        this.keymapApp = opt.appId;
        this.keymap = opt.preset;
        this.syncStepsUi?.();
        this.notify();
        window.setTimeout(() => {
          if (this.step === 3 && this.keymapApp === opt.appId) {
            this.goToStep(4);
          }
        }, 150);
      };

      setBtn.addEventListener("click", () => {
        chooseAndAdvance();
      });

      rowEl.append(left, setBtn);
      keymapScroll.append(rowEl);
      return { appId: opt.appId, rowEl, setBtn };
    });

    const { pane: step3 } = this.createStepShell({
      counterText: "2/3",
      stepName: "Keymap",
      titleText: "Keyboard shortcuts.",
      subtitleText: "Choose the editor shortcuts you already know.",
      prevStep: 2,
      bodyEl: keymapCardShell,
      fillBody: true,
    });

    // ---------------- P4: ACP AGENTS DETECTED ON THIS MAC (3/3) ----------------
    const { shellEl: agentsCardShell, scrollEl: agentsScroll } = this.createGroupedScrollShell();

    // Sort detected ACPs on this computer to the top!
    const sortedAgents = [...KNOWN_ACP_AGENT_CATALOG].sort((a, b) => {
      const aDet = this.detectedAgents.has(a.id) ? 0 : 1;
      const bDet = this.detectedAgents.has(b.id) ? 0 : 1;
      return aDet - bDet;
    });

    const agentRows: Array<{
      id: OnboardingAgentId;
      rowEl: HTMLDivElement;
      setBtn: HTMLButtonElement;
    }> = sortedAgents.map((agent) => {
      const isDetected = this.detectedAgents.has(agent.id);

      const rowEl = document.createElement("div");
      rowEl.className = "hilo-grouped-row";

      const leftWrap = document.createElement("div");
      leftWrap.className = "hilo-acp-left-wrap";

      const markEl = document.createElement("span");
      markEl.className = "hilo-acp-brand-mark";
      markEl.setAttribute("aria-hidden", "true");
      const bundledSvg = AGENT_ICONS[agent.id];
      if (bundledSvg) {
        markEl.innerHTML = bundledSvg;
      } else {
        markEl.textContent = agent.name.charAt(0);
      }

      const leftText = document.createElement("div");
      leftText.className = "hilo-opt-left";
      const titleEl = document.createElement("span");
      titleEl.className = "hilo-opt-title";
      titleEl.textContent = agent.name;
      const subEl = document.createElement("span");
      subEl.className = "hilo-opt-sub";
      subEl.textContent = isDetected ? "Detected on this Mac" : agent.description;
      leftText.append(titleEl, subEl);

      leftWrap.append(markEl, leftText);

      const setBtn = document.createElement("button");
      setBtn.type = "button";
      setBtn.className = "hilo-set-btn";
      setBtn.textContent = "Off";

      setBtn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        const wasOn = this.enabledAgents.has(agent.id);
        if (wasOn) {
          this.enabledAgents.delete(agent.id);
          this.acpEmblemHistory = this.acpEmblemHistory.filter((id) => id !== agent.id);
          if (this.activeEmblemAgentId === agent.id) {
            const previousAgentId = this.acpEmblemHistory[this.acpEmblemHistory.length - 1];
            if (previousAgentId !== undefined) {
              this.showAcpWireframeEmblem(previousAgentId);
            } else {
              this.clearAcpWireframeEmblem(true);
            }
          }
        } else {
          this.enabledAgents.add(agent.id);
          this.acpEmblemHistory = [
            ...this.acpEmblemHistory.filter((id) => id !== agent.id),
            agent.id,
          ];
          this.showAcpWireframeEmblem(agent.id);
        }
        this.syncStepsUi?.();
        this.notify();
      });

      rowEl.append(leftWrap, setBtn);
      agentsScroll.append(rowEl);
      return { id: agent.id, rowEl, setBtn };
    });

    const detectedCount = this.detectedAgents.size;
    const agentsSubtitle =
      detectedCount > 0
        ? `${detectedCount} installed ACP ${detectedCount === 1 ? "agent" : "agents"} detected and enabled.`
        : "Enable the ACP agents you want ready in Hilo.";

    const { pane: step4 } = this.createStepShell({
      counterText: "3/3",
      stepName: "Agents",
      titleText: "Connect your agents.",
      subtitleText: agentsSubtitle,
      prevStep: 3,
      ctaLabel: "Open Hilo",
      onCta: () => this.onContinueSetup?.(),
      bodyEl: agentsCardShell,
      fillBody: true,
    });

    this.stepPanes.set(1, step1);
    this.stepPanes.set(2, step2);
    this.stepPanes.set(3, step3);
    this.stepPanes.set(4, step4);

    container.append(step1, step2, step3, step4);

    this.syncStepsUi = () => {
      for (const t of themeTiles) {
        const selected = t.id === this.cardSurface;
        t.btn.dataset.selected = String(selected);
        t.stateEl.textContent = selected ? "Active" : "";
      }
      for (const k of keymapRows) {
        const active = k.appId === this.keymapApp;
        k.rowEl.dataset.selected = String(active);
        k.setBtn.dataset.active = String(active);
        k.setBtn.textContent = "Set";
      }
      for (const a of agentRows) {
        const enabled = this.enabledAgents.has(a.id);
        a.rowEl.dataset.selected = String(enabled);
        a.setBtn.dataset.active = String(enabled);
        a.setBtn.textContent = enabled ? "On" : "Off";
      }
    };
    this.syncStepsUi();

    this.headingEl = heading;
    this.bodyParaEl = body;
    this.footerEl = footer;
    this.applySmoothTextFade(-1);
  }

  /** Pure, calm, effortless smooth opacity fade — zero gimmicks, zero blur, zero bounce. */
  private applySmoothTextFade(elapsedSec: number): void {
    const heading = this.headingEl;
    const body = this.bodyParaEl;
    const footer = this.footerEl;
    if (!heading || !body || !footer) return;

    if (elapsedSec < 0) {
      heading.style.opacity = "0";
      body.style.opacity = "0";
      footer.style.opacity = "0";
      if (this.rightTipWrapEl) this.rightTipWrapEl.style.opacity = "0";
      return;
    }

    const hAlpha = easeInOutSine(clamp01(elapsedSec / 0.65));
    const bAlpha = easeInOutSine(clamp01((elapsedSec - 0.14) / 0.7));
    const fAlpha = easeInOutSine(clamp01((elapsedSec - 0.28) / 0.7));
    const tipAlpha = easeInOutSine(clamp01((elapsedSec - 0.24) / 0.78));

    heading.style.opacity = hAlpha.toFixed(3);
    body.style.opacity = bAlpha.toFixed(3);
    footer.style.opacity = fAlpha.toFixed(3);
    if (this.rightTipWrapEl) this.rightTipWrapEl.style.opacity = tipAlpha.toFixed(3);
  }

  replayAll(): void {
    this.resetWelcomeCopy();
    const now = performance.now();
    this.stageStartPerfMs = now;
    const leadSec = HiloWelcomeStage.DIM_FADE_SEC + HiloWelcomeStage.PAUSE_AFTER_DIM_SEC;
    this.logoStartPerfMs = now + leadSec * 1000;

    if (this.soundEnabled) {
      const snapTriggerSec = leadSec + this.getBeat1DurationSec() * 0.76 - 0.11;
      this.audio.scheduleFromStageTimeline(now, snapTriggerSec, true);
    }
  }

  /** Replays ONLY Beat 1 logo snap + onward (skipping the dim intro) with softened Sound 2 synced! */
  replayLogoSnapAndOnward(): void {
    this.resetWelcomeCopy();
    const now = performance.now();
    this.logoStartPerfMs = now;
    this.stageStartPerfMs = now - 6400;

    if (this.soundEnabled) {
      const snapTriggerSec = this.getBeat1DurationSec() * 0.76 - 0.11;
      this.audio.scheduleFromStageTimeline(now, snapTriggerSec, false);
    }
  }

  replayCardAndSnakeOnly(): void {
    this.audio.stopAll();
    this.resetWelcomeCopy();
    const now = performance.now();
    const beat1Sec = this.getBeat1DurationSec();
    this.logoStartPerfMs = now - (beat1Sec + 0.08) * 1000;
    this.stageStartPerfMs = this.logoStartPerfMs - 200;
  }

  setSoundEnabled(enabled: boolean): void {
    this.soundEnabled = enabled;
    if (!enabled) this.audio.stopAll();
    this.notify();
  }

  setSpeed(speed: EdgeLightSpeed): void {
    this.speed = speed;
    this.applyAttributes();
    if (this.deferAutoStart) {
      this.resetWelcomeCopy();
      if (this.dimmerBottomEl) this.dimmerBottomEl.style.opacity = "0";
      if (this.dimmerFullEl) this.dimmerFullEl.style.opacity = "0";
      if (this.cardEl) this.cardEl.style.opacity = "0";
      if (this.leftInnerCardEl) this.leftInnerCardEl.style.opacity = "0";
      this.stageStartPerfMs = performance.now() + 60_000;
      this.logoStartPerfMs = performance.now() + 70_000;
    } else {
      this.replayAll();
    }
    this.notify();
  }

  setDimLevel(level: ScreenDimLevel): void {
    this.dimLevel = level;
    this.applyAttributes();
    this.notify();
  }

  setCardSurface(surface: CardSurfaceTheme): void {
    if (this.step >= 2) {
      this.setCardSurfaceLive(surface);
      return;
    }
    this.cardSurface = surface;
    this.applyAttributes();
    this.syncStepsUi?.();
    this.replayAll();
    this.notify();
  }

  destroy(): void {
    window.removeEventListener("keydown", this.handleKeyDown);
    this.stopSystemThemeWatch?.();
    this.stopSystemThemeWatch = null;
    this.audio.stopAll();
    if (this.rafId !== undefined) {
      cancelAnimationFrame(this.rafId);
      this.rafId = undefined;
    }
    if (this.tipSwapTimeoutId !== undefined) {
      window.clearTimeout(this.tipSwapTimeoutId);
      this.tipSwapTimeoutId = undefined;
    }
    this.rightTipWrapEl = null;
    this.rightTipInnerEl = null;
    this.rightTipQuoteEl = null;
    this.acpEmblemHistory = [];
    for (const sb of this.thinScrollbars) sb.destroy();
    this.thinScrollbars = [];
    this.refreshScrollShadowsFns = [];
    this.dimmerEl = null;
    this.dimmerBottomEl = null;
    this.dimmerFullEl = null;
    this.cardEl = null;
    this.leftInnerCardEl = null;
    this.stepPanes.clear();
    this.syncStepsUi = null;
    this.clipStageEl = null;
    this.logoTransformGroupEl = null;
    this.upperPortalEl = null;
    this.lowerPortalEl = null;
    this.upperMoveEl = null;
    this.lowerMoveEl = null;
    this.upperFillEl = null;
    this.lowerFillEl = null;
    this.upperTrailEl = null;
    this.lowerTrailEl = null;
    this.upperSnakeHeadEl = null;
    this.lowerSnakeHeadEl = null;
    this.acpEmblemGroupEl = null;
    this.acpEmblemPairs = [];
    this.activeEmblemAgentId = null;
    this.acpEmblemStartPerfMs = null;
    this.acpEmblemFadeOutHiloStartMs = null;
    this.hiloResnakeStartPerfMs = null;
    this.activeDrag = null;
    this.rootEl?.remove();
    this.rootEl = null;
  }

  /** Fast, agile initial logo emergence + magnetic snap ("menos la aparición del logo, esa hazla más rápido"). */
  private getBeat1DurationSec(): number {
    return this.speed === "very-slow" ? 1.55 : this.speed === "slow" ? 1.12 : 0.82;
  }

  /** Calm, slow timing for everything after the initial logo snap ("deja todo en velocidad lento"). */
  private getTimeMultiplier(): number {
    return this.speed === "very-slow" ? 1.45 : this.speed === "slow" ? 1.08 : 0.75;
  }

  private applyAttributes(): void {
    if (!this.rootEl) return;
    this.rootEl.dataset.dim = this.dimLevel;
    this.rootEl.dataset.cardSurface = this.cardSurface;
  }

  private createRetinaCardSvg(): SVGSVGElement {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("viewBox", "-420 -265 840 530");
    svg.setAttribute("fill", "none");
    svg.classList.add("hilo-official-logo-svg");

    const defs = document.createElementNS(ns, "defs");

    const slitGradUpper = document.createElementNS(ns, "linearGradient");
    slitGradUpper.setAttribute("id", "hilo-slit-grad-upper");
    slitGradUpper.setAttribute("gradientUnits", "userSpaceOnUse");
    slitGradUpper.setAttribute("x1", "-68");
    slitGradUpper.setAttribute("y1", "156");
    slitGradUpper.setAttribute("x2", "-6");
    slitGradUpper.setAttribute("y2", "127");
    const su0 = document.createElementNS(ns, "stop");
    su0.setAttribute("offset", "0%");
    su0.setAttribute("stop-color", "white");
    su0.setAttribute("stop-opacity", "0");
    const su1 = document.createElementNS(ns, "stop");
    su1.setAttribute("offset", "100%");
    su1.setAttribute("stop-color", "white");
    su1.setAttribute("stop-opacity", "1");
    slitGradUpper.append(su0, su1);

    const slitMaskUpper = document.createElementNS(ns, "mask");
    slitMaskUpper.setAttribute("id", "hilo-slit-mask-upper");
    slitMaskUpper.setAttribute("maskUnits", "userSpaceOnUse");
    slitMaskUpper.setAttribute("x", "-600");
    slitMaskUpper.setAttribute("y", "-600");
    slitMaskUpper.setAttribute("width", "1600");
    slitMaskUpper.setAttribute("height", "1600");
    const slitRectUpper = document.createElementNS(ns, "rect");
    slitRectUpper.setAttribute("x", "-600");
    slitRectUpper.setAttribute("y", "-600");
    slitRectUpper.setAttribute("width", "1600");
    slitRectUpper.setAttribute("height", "1600");
    slitRectUpper.setAttribute("fill", "url(#hilo-slit-grad-upper)");
    slitMaskUpper.append(slitRectUpper);

    const slitGradLower = document.createElementNS(ns, "linearGradient");
    slitGradLower.setAttribute("id", "hilo-slit-grad-lower");
    slitGradLower.setAttribute("gradientUnits", "userSpaceOnUse");
    slitGradLower.setAttribute("x1", "336");
    slitGradLower.setAttribute("y1", "60");
    slitGradLower.setAttribute("x2", "274");
    slitGradLower.setAttribute("y2", "89");
    const sl0 = document.createElementNS(ns, "stop");
    sl0.setAttribute("offset", "0%");
    sl0.setAttribute("stop-color", "white");
    sl0.setAttribute("stop-opacity", "0");
    const sl1 = document.createElementNS(ns, "stop");
    sl1.setAttribute("offset", "100%");
    sl1.setAttribute("stop-color", "white");
    sl1.setAttribute("stop-opacity", "1");
    slitGradLower.append(sl0, sl1);

    const slitMaskLower = document.createElementNS(ns, "mask");
    slitMaskLower.setAttribute("id", "hilo-slit-mask-lower");
    slitMaskLower.setAttribute("maskUnits", "userSpaceOnUse");
    slitMaskLower.setAttribute("x", "-600");
    slitMaskLower.setAttribute("y", "-600");
    slitMaskLower.setAttribute("width", "1600");
    slitMaskLower.setAttribute("height", "1600");
    const slitRectLower = document.createElementNS(ns, "rect");
    slitRectLower.setAttribute("x", "-600");
    slitRectLower.setAttribute("y", "-600");
    slitRectLower.setAttribute("width", "1600");
    slitRectLower.setAttribute("height", "1600");
    slitRectLower.setAttribute("fill", "url(#hilo-slit-grad-lower)");
    slitMaskLower.append(slitRectLower);

    defs.append(slitGradUpper, slitMaskUpper, slitGradLower, slitMaskLower);

    const xformGroup = document.createElementNS(ns, "g");

    // Note `pathLength="1"` on trailPath & snakeHeadPath: normalizes exact closed Bezier arc length
    // to 1.000000 natively inside WebKit's C++ vector engine so NO rounded corner is ever skipped!
    const buildRibbonAssembly = (pathD: string, maskId: string) => {
      const portal = document.createElementNS(ns, "g");
      portal.setAttribute("mask", `url(#${maskId})`);
      const move = document.createElementNS(ns, "g");

      const fillPath = document.createElementNS(ns, "path");
      fillPath.setAttribute("d", pathD);
      fillPath.setAttribute("fill", "#FFFFFF");

      const trailPath = document.createElementNS(ns, "path");
      trailPath.setAttribute("d", pathD);
      trailPath.setAttribute("pathLength", "1");
      trailPath.setAttribute("fill", "none");
      trailPath.setAttribute("stroke", "#FFFFFF");
      trailPath.setAttribute("stroke-linecap", "round");
      trailPath.setAttribute("stroke-linejoin", "round");
      trailPath.setAttribute("stroke-opacity", "0");

      const snakeHeadPath = document.createElementNS(ns, "path");
      snakeHeadPath.setAttribute("d", pathD);
      snakeHeadPath.setAttribute("pathLength", "1");
      snakeHeadPath.setAttribute("fill", "none");
      snakeHeadPath.setAttribute("stroke", "#FFFFFF");
      snakeHeadPath.setAttribute("stroke-linecap", "round");
      snakeHeadPath.setAttribute("stroke-linejoin", "round");
      snakeHeadPath.setAttribute("stroke-opacity", "0");

      move.append(fillPath, trailPath, snakeHeadPath);
      portal.append(move);
      return { portal, move, fillPath, trailPath, snakeHeadPath };
    };

    const upper = buildRibbonAssembly(OFFICIAL_UPPER_PATH, "hilo-slit-mask-upper");
    const lower = buildRibbonAssembly(OFFICIAL_LOWER_PATH, "hilo-slit-mask-lower");

    const acpEmblemGroup = document.createElementNS(ns, "g");

    xformGroup.append(upper.portal, lower.portal);
    svg.append(defs, xformGroup, acpEmblemGroup);

    this.logoTransformGroupEl = xformGroup;
    this.acpEmblemGroupEl = acpEmblemGroup;
    this.upperPortalEl = upper.portal;
    this.lowerPortalEl = lower.portal;
    this.upperMoveEl = upper.move;
    this.lowerMoveEl = lower.move;
    this.upperFillEl = upper.fillPath;
    this.lowerFillEl = lower.fillPath;
    this.upperTrailEl = upper.trailPath;
    this.lowerTrailEl = lower.trailPath;
    this.upperSnakeHeadEl = upper.snakeHeadPath;
    this.lowerSnakeHeadEl = lower.snakeHeadPath;
    return svg;
  }

  private setLogoTransform(txPx: number, tyPx: number, relScale: number): void {
    const s = BASE_LOGO_SCALE * relScale;
    this.logoTransformGroupEl?.setAttribute(
      "transform",
      `translate(${txPx.toFixed(2)} ${tyPx.toFixed(2)}) scale(${s.toFixed(5)}) translate(-134 -108)`,
    );
  }

  private resetSnakeStrokes(inkHex: string, fillAlpha: number): void {
    for (const fillEl of [this.upperFillEl, this.lowerFillEl]) {
      if (!fillEl) continue;
      fillEl.setAttribute("fill", inkHex);
      fillEl.setAttribute("fill-opacity", fillAlpha.toFixed(3));
    }
    for (const strokeEl of [
      this.upperTrailEl,
      this.lowerTrailEl,
      this.upperSnakeHeadEl,
      this.lowerSnakeHeadEl,
    ]) {
      strokeEl?.setAttribute("stroke-opacity", "0");
    }
  }

  /**
   * Whisper-subtle, continuous `pathLength="1"` snake drawing:
   * - Covers 100.0% of the closed contour including every rounded corner (`drawP -> 1` => `dasharray="none"`!).
   * - Soft, understated opacity (`0.13` trail, `0.34` leading snake glint) so the border is delicate.
   */
  private applySnakeStroke(
    trailEl: SVGGeometryElement | null,
    headEl: SVGGeometryElement | null,
    progress: number,
    totalScale: number,
    inkHex: string,
  ): void {
    if (!trailEl || !headEl) return;
    const thinLocalWidth = 0.72 / totalScale;
    const headLocalWidth = 0.98 / totalScale;

    if (progress <= 0) {
      trailEl.setAttribute("stroke-opacity", "0");
      headEl.setAttribute("stroke-opacity", "0");
      return;
    }

    const drawP = easeInOutCubic(clamp01(progress / 0.88));
    const subtleTrailAlpha = this.cardSurface === "light" ? "0.22" : "0.14";

    trailEl.setAttribute("stroke", inkHex);
    trailEl.setAttribute("stroke-width", thinLocalWidth.toFixed(3));
    if (drawP >= 0.999) {
      // Once the snake finishes its lap, remove dasharray completely so the closed contour is 100% seamless
      trailEl.removeAttribute("stroke-dasharray");
      trailEl.removeAttribute("stroke-dashoffset");
    } else {
      trailEl.setAttribute("stroke-dasharray", `${drawP.toFixed(4)} 2`);
      trailEl.setAttribute("stroke-dashoffset", "0");
    }
    trailEl.setAttribute("stroke-opacity", subtleTrailAlpha);

    // Subtle leading snake segment (20% of normalized perimeter 1.0) riding the tip of `drawP`
    const snakeSeg = 0.2;
    const segVisible = Math.min(snakeSeg, drawP);
    const segStart = Math.max(0, drawP - segVisible);
    const headFade =
      progress < 0.8 ? Math.min(1, progress / 0.14) : Math.max(0, 1 - (progress - 0.8) / 0.2);
    const headPeak = this.cardSurface === "light" ? 0.52 : 0.34;

    headEl.setAttribute("stroke", inkHex);
    headEl.setAttribute("stroke-width", headLocalWidth.toFixed(3));
    headEl.setAttribute("stroke-dasharray", `0 ${segStart.toFixed(4)} ${segVisible.toFixed(4)} 3`);
    headEl.setAttribute("stroke-dashoffset", "0");
    headEl.setAttribute("stroke-opacity", (headPeak * headFade).toFixed(3));
  }

  private updateChoreography(nowMs: number): void {
    const upperMove = this.upperMoveEl;
    const lowerMove = this.lowerMoveEl;
    const card = this.cardEl;
    const leftInner = this.leftInnerCardEl;
    const clipStage = this.clipStageEl;
    const dimmer = this.dimmerEl;
    if (!upperMove || !lowerMove || !card || !leftInner || !clipStage || !dimmer) return;

    const tm = this.getTimeMultiplier();
    const beat1Dur = this.getBeat1DurationSec();
    const poiseAfterSnap = 0.18 * tm;
    const cardOpenDur = 0.92 * tm;
    const poiseAfterOpen = 0.12 * tm;
    const morphDur = 1.55 * tm;

    const tCardOpenStart = beat1Dur + poiseAfterSnap;
    const tCardOpenEnd = tCardOpenStart + cardOpenDur;
    const tMorphStart = tCardOpenEnd + poiseAfterOpen;
    const inkColor = this.cardSurface === "light" ? "#111111" : "#FFFFFF";

    // 1) Slow, organic bottom-up radial diffusion over 2.4s (NO translating line/rectangle!):
    //    - dimmerBottom wells up softly from the bottom dome (0.0s -> 1.65s)
    //    - dimmerFull diffuses seamlessly into the upper half (0.55s -> 2.40s) inside the isolated
    //      `--hilo-dim-alpha` group so the bottom never double-darkens!
    // 2) Holds a 0.75s stillness interval after full diffusion before the logo emerges.
    // 3) Smoothly dissolves back to 0 as the Card opens!
    const stageElapsed = (nowMs - this.stageStartPerfMs) / 1000;
    const logoElapsed = (nowMs - this.logoStartPerfMs) / 1000;
    const dimScale = this.dimLevel === "soft" ? 0.78 : 1;

    if (logoElapsed < tCardOpenStart) {
      const bottomP = easeInOutSine(clamp01(stageElapsed / (HiloWelcomeStage.DIM_FADE_SEC * 0.68)));
      const fullP = easeInOutSine(
        clamp01(
          (stageElapsed - HiloWelcomeStage.DIM_FADE_SEC * 0.24) /
            (HiloWelcomeStage.DIM_FADE_SEC * 0.76),
        ),
      );
      dimmer.style.opacity = String(dimScale);
      if (this.dimmerBottomEl) this.dimmerBottomEl.style.opacity = bottomP.toFixed(3);
      if (this.dimmerFullEl) this.dimmerFullEl.style.opacity = fullP.toFixed(3);
    } else {
      const dimOut =
        1 - easeOutQuint(clamp01((logoElapsed - tCardOpenStart) / (cardOpenDur * 0.85)));
      dimmer.style.opacity = (dimScale * dimOut).toFixed(3);
      if (this.dimmerBottomEl) this.dimmerBottomEl.style.opacity = "1";
      if (this.dimmerFullEl) this.dimmerFullEl.style.opacity = "1";
    }

    if (logoElapsed <= 0) {
      upperMove.style.opacity = "0";
      lowerMove.style.opacity = "0";
      card.style.opacity = "0";
      leftInner.style.opacity = "0";
      clipStage.dataset.clipped = "false";
      this.setLogoTransform(0, 0, 1);
      return;
    }

    upperMove.style.opacity = "1";
    lowerMove.style.opacity = "1";

    // =========================================================================
    // BEAT 1 (FASTER): Logo halves (pure white in dark, pure black #111111 in light!)
    //                  emerge along -25.08° slope, accelerate & snap!
    // =========================================================================
    if (logoElapsed < tCardOpenStart) {
      this.upperPortalEl?.setAttribute("mask", "url(#hilo-slit-mask-upper)");
      this.lowerPortalEl?.setAttribute("mask", "url(#hilo-slit-mask-lower)");
      clipStage.dataset.clipped = "false";
      this.setLogoTransform(0, 0, 1);
      card.style.opacity = "0";
      leftInner.style.opacity = "0";
      this.resetSnakeStrokes(inkColor, 1);

      const s = magneticAcceleratingSnap(logoElapsed, beat1Dur);
      const travelUnits = 272;
      const ux = -travelUnits * s * RAIL_UX;
      const uy = -travelUnits * s * RAIL_UY;
      const lx = travelUnits * s * RAIL_UX;
      const ly = travelUnits * s * RAIL_UY;

      upperMove.setAttribute("transform", `translate(${ux.toFixed(2)} ${uy.toFixed(2)})`);
      lowerMove.setAttribute("transform", `translate(${lx.toFixed(2)} ${ly.toFixed(2)})`);
      return;
    }

    this.upperPortalEl?.removeAttribute("mask");
    this.lowerPortalEl?.removeAttribute("mask");
    upperMove.setAttribute("transform", "translate(0 0)");
    lowerMove.setAttribute("transform", "translate(0 0)");

    // =========================================================================
    // BEAT 2 (SLOW): Icon STAYS CENTERED while borderless 840x530 Card opens!
    // =========================================================================
    if (logoElapsed < tMorphStart) {
      clipStage.dataset.clipped = "false";
      this.setLogoTransform(0, 0, 1);
      leftInner.style.opacity = "0";

      const rawOpen = clamp01((logoElapsed - tCardOpenStart) / cardOpenDur);
      const openEase = easeOutQuint(rawOpen);

      const curW = INITIAL_CARD_W + (TARGET_CARD_W - INITIAL_CARD_W) * openEase;
      const curH = INITIAL_CARD_H + (TARGET_CARD_H - INITIAL_CARD_H) * openEase;
      const fade = Math.min(1, rawOpen / 0.22);

      card.style.opacity = fade.toFixed(3);
      card.style.width = `${curW.toFixed(1)}px`;
      card.style.height = `${curH.toFixed(1)}px`;

      this.resetSnakeStrokes(inkColor, 1);
      return;
    }

    // =========================================================================
    // BEAT 3 (SIMULTANEOUS):
    //   1) Icon grows to 3.1x & glides top-right (+288px, -118px) drawing a subtle,
    //      100% closed `pathLength="1"` snake hairline border, AND
    //   2) Borderless left inner Card materializes smoothly on the left half!
    // =========================================================================
    card.style.opacity = "1";
    card.style.width = `${TARGET_CARD_W}px`;
    card.style.height = `${TARGET_CARD_H}px`;
    clipStage.dataset.clipped = "true";

    const rawMorph = clamp01((logoElapsed - tMorphStart) / morphDur);
    if (rawMorph >= 0.995) {
      this.introFinished = true;
    }
    const moveEase = easeOutQuint(rawMorph);

    const targetScale = 3.1;
    const targetX = 288;
    const targetY = -118;

    const curScale = 1 + (targetScale - 1) * moveEase;
    const curX = targetX * moveEase;
    const curY = targetY * moveEase;
    this.setLogoTransform(curX, curY, curScale);

    const leftCardP = easeOutQuint(clamp01((rawMorph - 0.04) / 0.78));
    const leftOffsetX = (1 - leftCardP) * -18;
    const leftScale = 0.965 + 0.035 * leftCardP;
    leftInner.style.opacity = leftCardP.toFixed(3);
    leftInner.style.transform = `translate3d(${leftOffsetX.toFixed(2)}px, 0, 0) scale(${leftScale.toFixed(4)})`;

    if (this.textAnimStartMs === null && rawMorph >= 0.45) {
      this.textAnimStartMs = nowMs;
      this.lastTipSwitchPerfMs = nowMs;
    }
    if (this.textAnimStartMs !== null) {
      this.applySmoothTextFade((nowMs - this.textAnimStartMs) / 1000);
      if (this.lastTipSwitchPerfMs === 0) {
        this.lastTipSwitchPerfMs = nowMs;
      } else if (nowMs - this.lastTipSwitchPerfMs >= 16_000) {
        this.lastTipSwitchPerfMs = nowMs;
        this.advanceEditorialTip();
      }
    }

    const fillAlpha = 1 - easeOutQuint(clamp01(rawMorph / 0.48));
    for (const fillEl of [this.upperFillEl, this.lowerFillEl]) {
      if (!fillEl) continue;
      fillEl.setAttribute("fill", inkColor);
      fillEl.setAttribute("fill-opacity", fillAlpha.toFixed(3));
    }

    let snakeUpperP = clamp01((rawMorph - 0.05) / 0.86);
    let snakeLowerP = clamp01((rawMorph - 0.14) / 0.85);
    if (this.hiloResnakeStartPerfMs !== null) {
      const resnakeSec = (nowMs - this.hiloResnakeStartPerfMs) / 1000;
      snakeUpperP = clamp01(resnakeSec / 0.95);
      snakeLowerP = clamp01((resnakeSec - 0.08) / 0.95);
      if (snakeLowerP >= 1) {
        this.hiloResnakeStartPerfMs = null;
      }
    }
    const hiloTotalScale = BASE_LOGO_SCALE * curScale;

    this.applySnakeStroke(
      this.upperTrailEl,
      this.upperSnakeHeadEl,
      snakeUpperP,
      hiloTotalScale,
      inkColor,
    );
    this.applySnakeStroke(
      this.lowerTrailEl,
      this.lowerSnakeHeadEl,
      snakeLowerP,
      hiloTotalScale,
      inkColor,
    );

    // When an ACP agent is selected on Step 4, fade out Hilo's wireframe and snake-draw the ACP icon!
    if (
      this.activeEmblemAgentId !== null &&
      this.acpEmblemStartPerfMs !== null &&
      this.acpEmblemGroupEl
    ) {
      const fadeOutElapsed =
        this.acpEmblemFadeOutHiloStartMs !== null
          ? (nowMs - this.acpEmblemFadeOutHiloStartMs) / 1000
          : 1;
      const hiloFade = Math.max(0, 1 - fadeOutElapsed / 0.18);
      if (this.logoTransformGroupEl) {
        this.logoTransformGroupEl.style.opacity = hiloFade.toFixed(3);
      }

      const acpElapsed = (nowMs - this.acpEmblemStartPerfMs) / 1000;
      const settleEase = easeOutQuint(clamp01(acpElapsed / 0.95));
      const animScale = 0.93 + 0.07 * settleEase;
      const acpTotalScale = this.acpEmblemUnitScale * animScale;
      const tx = 284;
      const ty = -108;

      this.acpEmblemGroupEl.style.opacity = "1";
      this.acpEmblemGroupEl.setAttribute(
        "transform",
        `translate(${tx} ${ty}) scale(${acpTotalScale.toFixed(5)}) translate(${(-this.acpEmblemCenterX).toFixed(3)} ${(-this.acpEmblemCenterY).toFixed(3)})`,
      );

      for (let i = 0; i < this.acpEmblemPairs.length; i++) {
        const pair = this.acpEmblemPairs[i];
        if (!pair) continue;
        const stagger = Math.min(0.24, i * 0.055);
        const pairP = clamp01((acpElapsed - stagger) / 1.05);
        this.applySnakeStroke(pair.trailEl, pair.headEl, pairP, acpTotalScale, inkColor);
      }
    } else if (this.acpEmblemGroupEl) {
      this.acpEmblemGroupEl.style.opacity = "0";
    }
  }

  private notify(): void {
    this.onStateChange?.(this.getState());
  }
}
