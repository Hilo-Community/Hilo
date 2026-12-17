import {
  CHAT_WIDTH,
  CODE_FONTS,
  CODE_FONT_SIZE,
  type CodeFont,
  REDUCE_MOTION,
  type ReduceMotion,
  TOOL_DENSITIES,
  type Theme,
  type ToolDensity,
  UI_FONTS,
  type UiFont,
  type UiPreferences,
  ZOOM,
} from "../../stores/preferences/ui-preferences.js";
import { Picker, card, row, stepper, toggle } from "../controls.js";

const THEMES = ["System", "Light", "Dark"] as const;
type ThemeLabel = (typeof THEMES)[number];
const label = (theme: Theme): ThemeLabel =>
  theme === "system" ? "System" : theme === "light" ? "Light" : "Dark";

const SAMPLE_CALLS = [
  ["Edited math.ts", "+4 -1", "diff"],
  ["Edited README.md", "+5 -1", "diff"],
  ["Ran focused tests", "npm test", "command"],
  ["Ran type-check", "npm run", "command"],
] as const;

/** A made-up turn drawn at `density`: one summary, one line per call, or each call's body. */
function drawDensity(doc: Document, target: HTMLElement, density: ToolDensity): void {
  const line = (name: string, detail: string) => {
    const element = doc.createElement("div");
    element.className = "hilo-density-line";
    const strong = doc.createElement("span");
    strong.textContent = name;
    const muted = doc.createElement("span");
    muted.textContent = ` ${detail}`;
    element.append(strong, muted);
    return element;
  };
  target.dataset.density = density;
  if (density === "compact") {
    target.replaceChildren(line("Edited", "2 files, ran 2 commands"));
    return;
  }
  target.replaceChildren(
    ...SAMPLE_CALLS.map(([name, detail, kind]) => {
      if (density === "normal") return line(name, detail);
      const card = doc.createElement("div");
      card.className = "hilo-density-card";
      const bars = doc.createElement("div");
      bars.className = "hilo-density-bars";
      for (const tone of kind === "diff" ? ["-", "-", "+", "+"] : ["", ""]) {
        const bar = doc.createElement("i");
        bar.dataset.tone = tone;
        bars.append(bar);
      }
      card.append(line(name, detail), bars);
      return card;
    }),
  );
}

const MOTION = ["System", "On", "Off"] as const;
type MotionLabel = (typeof MOTION)[number];
const motionLabel = (motion: ReduceMotion): MotionLabel =>
  MOTION[REDUCE_MOTION.indexOf(motion)] ?? "System";

/** Theme and how agent conversations are drawn; every choice applies immediately. */
export class AppearancePanel {
  readonly element: HTMLElement;
  private readonly picker: Picker<ThemeLabel>;
  private readonly fontPickers: ReadonlyArray<{ close(): void }>;
  private readonly unsubscribe: () => void;

  constructor(doc: Document, preferences: UiPreferences) {
    const state = preferences.getState();
    this.element = doc.createElement("section");
    this.element.className = "hilo-general hilo-appearance";
    this.element.setAttribute("aria-label", "Appearance");

    const title = doc.createElement("h2");
    title.textContent = "Appearance";
    const heading = doc.createElement("h3");
    heading.textContent = "Agent Conversations";

    this.picker = new Picker<ThemeLabel>(doc, {
      label: "Theme",
      labelId: "hilo-general-theme-label",
      values: THEMES,
      current: label(state.theme),
      checkAtEnd: true,
      onChoose: (value) => preferences.setTheme(value.toLowerCase() as Theme),
    });

    const density = this.slider(doc, {
      labelId: "hilo-general-density-label",
      min: 0,
      max: TOOL_DENSITIES.length - 1,
      step: 1,
      value: TOOL_DENSITIES.indexOf(state.toolDensity),
      ends: ["Compact", "Detailed"],
      onInput: (value) => {
        const toolDensity = TOOL_DENSITIES[value] ?? "normal";
        drawDensity(doc, densityPreview, toolDensity);
        preferences.setAppearance({ toolDensity });
      },
    });
    // The middle step is marked on the track; the popover shows what each step looks like.
    density.classList.add("has-middle-mark");
    const densityPreview = doc.createElement("div");
    densityPreview.className = "hilo-density-preview";
    densityPreview.setAttribute("aria-hidden", "true");
    drawDensity(doc, densityPreview, state.toolDensity);
    density.append(densityPreview);
    const width = this.slider(doc, {
      labelId: "hilo-general-width-label",
      min: CHAT_WIDTH.minPx,
      max: CHAT_WIDTH.maxPx,
      step: CHAT_WIDTH.stepPx,
      value: state.chatWidthPx,
      ends: ["Narrow", "Wide"],
      readout: (value) => `${value}px`,
      onInput: (chatWidthPx) => preferences.setAppearance({ chatWidthPx }),
    });

    const typography = doc.createElement("h3");
    typography.textContent = "Typography";
    const uiFont = new Picker<UiFont>(doc, {
      label: "UI Font Family",
      labelId: "hilo-general-ui-font-label",
      values: Object.keys(UI_FONTS) as UiFont[],
      current: state.uiFont,
      checkAtEnd: true,
      onChoose: (value) => preferences.setAppearance({ uiFont: value }),
    });
    const codeFont = new Picker<CodeFont>(doc, {
      label: "Code Font Family",
      labelId: "hilo-general-code-font-label",
      values: Object.keys(CODE_FONTS) as CodeFont[],
      current: state.codeFont,
      checkAtEnd: true,
      onChoose: (value) => preferences.setAppearance({ codeFont: value }),
    });
    const motion = new Picker<MotionLabel>(doc, {
      label: "Reduce Motion",
      labelId: "hilo-general-motion-label",
      values: MOTION,
      current: motionLabel(state.reduceMotion),
      checkAtEnd: true,
      onChoose: (value) =>
        preferences.setAppearance({ reduceMotion: value.toLowerCase() as ReduceMotion }),
    });
    this.fontPickers = [uiFont, codeFont, motion];
    const section = (name: string, content: HTMLElement) => {
      const title = doc.createElement("h3");
      title.textContent = name;
      return [title, content];
    };
    const extras = [
      ...section(
        "High Contrast",
        card(
          doc,
          row(
            doc,
            "contrast",
            "Follow System High Contrast",
            "Raise contrast when your OS is in a high contrast mode",
            toggle(
              doc,
              state.followHighContrast,
              "hilo-general-contrast-label",
              (followHighContrast) => preferences.setAppearance({ followHighContrast }),
            ),
          ),
        ),
      ),
      ...section(
        "Motion",
        card(
          doc,
          row(
            doc,
            "motion",
            "Reduce Motion",
            "Minimize interface animations. System follows your OS preference.",
            motion.element,
          ),
        ),
      ),
      ...section(
        "Fun",
        card(
          doc,
          row(
            doc,
            "confetti",
            "Give the Agent a Confetti Cannon",
            "Celebrate with a shower of confetti when an agent finishes",
            toggle(doc, state.confetti, "hilo-general-confetti-label", (confetti) =>
              preferences.setAppearance({ confetti }),
            ),
          ),
        ),
      ),
    ];
    const typographyCard = card(
      doc,
      row(
        doc,
        "zoom",
        "Zoom",
        "Scale of the main Hilo window",
        stepper(doc, "Zoom", ZOOM, state.zoomPercent, " %", (zoomPercent) =>
          preferences.setAppearance({ zoomPercent }),
        ),
      ),
      row(
        doc,
        "code-size",
        "Code Font Size",
        "Font size for code editors and diffs",
        stepper(doc, "Code Font Size", CODE_FONT_SIZE, state.codeFontSizePx, "", (codeFontSizePx) =>
          preferences.setAppearance({ codeFontSizePx }),
        ),
      ),
      row(
        doc,
        "ui-font",
        "UI Font Family",
        "Override the Hilo user interface typeface",
        uiFont.element,
      ),
      row(
        doc,
        "code-font",
        "Code Font Family",
        "Override the font for code editors and diffs",
        codeFont.element,
      ),
      this.preview(doc),
      row(
        doc,
        "smoothing",
        "Font Smoothing",
        "Use native macOS font anti-aliasing",
        toggle(doc, state.fontSmoothing, "hilo-general-smoothing-label", (fontSmoothing) =>
          preferences.setAppearance({ fontSmoothing }),
        ),
      ),
    );

    this.element.append(
      title,
      card(
        doc,
        row(doc, "theme", "Theme", "Choose between light and dark themes", this.picker.element),
      ),
      heading,
      card(
        doc,
        row(
          doc,
          "density",
          "Tool Call Density",
          "Adjust how much detail is shown for tool calls",
          density,
        ),
        row(doc, "width", "Chat Width", "Set the maximum width of Agent conversations", width),
        row(
          doc,
          "wrap",
          "Code Block Word Wrap",
          "Wrap long lines in Agent conversation code blocks",
          toggle(doc, state.codeWrap, "hilo-general-wrap-label", (codeWrap) =>
            preferences.setAppearance({ codeWrap }),
          ),
        ),
        row(
          doc,
          "diff",
          "Themed Diff Backgrounds",
          "Use themed background colors for inline code diffs",
          toggle(doc, state.diffBackgrounds, "hilo-general-diff-label", (diffBackgrounds) =>
            preferences.setAppearance({ diffBackgrounds }),
          ),
        ),
      ),
      typography,
      typographyCard,
      ...extras,
    );

    this.unsubscribe = preferences.subscribeSelector(
      (next) => next.theme,
      (theme) => this.picker.setValue(label(theme)),
    );
  }

  destroy(): void {
    this.picker.close();
    for (const picker of this.fontPickers) picker.close();
    this.unsubscribe();
    this.element.remove();
  }

  /** A fixed sample diff, drawn with the chosen code font and size. */
  private preview(doc: Document): HTMLElement {
    const element = doc.createElement("div");
    element.className = "hilo-font-preview";
    element.setAttribute("aria-hidden", "true");
    for (const [kind, number, text] of [
      ["-", "1", "return a + b;"],
      ["+", "1", "const result = a + b;"],
      ["+", "2", "return result;"],
    ] as const) {
      const line = doc.createElement("div");
      line.dataset.kind = kind;
      const gutter = doc.createElement("span");
      gutter.textContent = number;
      const code = doc.createElement("code");
      code.textContent = text;
      line.append(gutter, code);
      element.append(line);
    }
    return element;
  }

  private slider(
    doc: Document,
    options: {
      labelId: string;
      min: number;
      max: number;
      step: number;
      value: number;
      ends: readonly [string, string];
      readout?: (value: number) => string;
      onInput: (value: number) => void;
    },
  ): HTMLElement {
    const element = doc.createElement("div");
    element.className = "hilo-slider";
    const input = doc.createElement("input");
    input.type = "range";
    input.min = String(options.min);
    input.max = String(options.max);
    input.step = String(options.step);
    input.value = String(options.value);
    input.setAttribute("aria-labelledby", options.labelId);
    const legend = doc.createElement("div");
    legend.className = "hilo-slider-legend";
    const [start, middle, end] = [0, 1, 2].map(() => doc.createElement("span"));
    if (start && middle && end) {
      start.textContent = options.ends[0];
      middle.className = "hilo-slider-value";
      middle.textContent = options.readout?.(options.value) ?? "";
      end.textContent = options.ends[1];
      legend.append(start, middle, end);
      input.addEventListener("input", () => {
        const value = Number(input.value);
        middle.textContent = options.readout?.(value) ?? "";
        options.onInput(value);
      });
    }
    element.append(input, legend);
    return element;
  }
}
