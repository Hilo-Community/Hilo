// A webview can regain window focus without changing its active element.
// Keep one listener per document and never retain removed inputs through it.
const observedDocuments = new WeakSet<Document>();
const refreshCaret = new WeakMap<Element, () => void>();

/** Native single-line editing with a shared 1px caret. */
export function textInput(doc: Document, className?: string): HTMLInputElement {
  const input = doc.createElement("input");
  input.className = "hilo-text-input";

  if (className) input.classList.add(className);
  input.spellcheck = false;
  input.setAttribute("autocorrect", "off");
  input.autocapitalize = "off";

  const update = (restart: boolean) => {
    const start = input.selectionStart;
    if (doc.activeElement !== input || start === null || start !== input.selectionEnd) {
      input.style.removeProperty("--hilo-caret-x");
      return;
    }

    const style = doc.defaultView?.getComputedStyle(input);
    if (!style) return;
    // Measure a collapsed range in the same font so kerning and bidirectional runs
    // are laid out by the browser. Never copy a credential into the mirror.
    const mirror = doc.createElement("span");
    mirror.style.cssText =
      "position:fixed;left:0;top:0;visibility:hidden;white-space:pre;width:max-content";
    mirror.style.font = style.font;
    mirror.style.fontFamily = style.fontFamily;
    mirror.style.fontSize = style.fontSize;
    mirror.style.fontWeight = style.fontWeight;
    mirror.style.letterSpacing = style.letterSpacing;
    mirror.style.direction = style.direction;
    mirror.style.setProperty(
      "-webkit-text-security",
      style.getPropertyValue("-webkit-text-security"),
    );
    const text = doc.createTextNode(input.type === "password" ? "•".repeat(start) : input.value);
    mirror.append(text);
    doc.body.append(mirror);
    const range = doc.createRange();
    range.setStart(text, start);
    range.collapse(true);
    const offset = range.getBoundingClientRect().left - mirror.getBoundingClientRect().left;
    mirror.remove();

    const width =
      input.clientWidth -
      Number.parseFloat(style.paddingLeft) -
      Number.parseFloat(style.paddingRight);
    const x = Math.round(offset - input.scrollLeft);
    const position = `${Math.min(x, width - 1)}px`;
    if (restart || input.style.getPropertyValue("--hilo-caret-x") !== position) {
      input.style.setProperty("--hilo-caret-x", position);
      for (const animation of input.getAnimations?.() ?? []) {
        if ("animationName" in animation && animation.animationName === "hilo-caret-blink") {
          animation.currentTime = 0;
          animation.play();
        }
      }
    }
  };

  // WebKit reports offset zero during focus, before placing the selection at
  // the click. Read the final selection and scroll offset together before paint.
  const view = doc.defaultView;
  let frame: number | undefined;
  let restart = false;
  const schedule = (event?: Event) => {
    if (!view || doc.activeElement !== input) return;
    restart ||= !event || event.type === "focus" || event.type === "input";
    if (frame !== undefined) return;
    frame = view.requestAnimationFrame(() => {
      frame = undefined;
      update(restart);
      restart = false;
    });
  };
  refreshCaret.set(input, schedule);
  if (view && !observedDocuments.has(doc)) {
    observedDocuments.add(doc);
    view.addEventListener("focus", () => {
      if (doc.activeElement) refreshCaret.get(doc.activeElement)?.();
    });
  }
  input.addEventListener("blur", () => {
    if (frame !== undefined) view?.cancelAnimationFrame(frame);
    frame = undefined;
    input.style.removeProperty("--hilo-caret-x");
  });
  for (const event of ["focus", "input", "selectionchange", "select", "scroll", "keyup", "click"]) {
    input.addEventListener(event, schedule);
  }
  return input;
}
