/**
 * A one-line label that may be longer than its room (a session's title in a panel header or the
 * sidebar). When it does not fit, the cut edge fades out instead of ending in "…"; while the
 * pointer rests on it, the text glides along so it can be read to its end, and glides back when
 * the pointer leaves.
 *
 * The text is scrolled with `scrollLeft` inside the element itself, so its content stays the
 * plain text other code sets (`textContent`), with no wrapper to keep in step.
 */

/** Reading speed of the glide, in px per second. */
const SPEED = 45;
/** A short look at the start before it moves. */
const START_DELAY_MS = 450;
/** Back to the start when the pointer leaves: quick. */
const RETURN_MS = 220;

export interface Marquee {
  /** Re-measure (the text or the room changed). */
  update(): void;
  destroy(): void;
}

export function attachMarquee(element: HTMLElement): Marquee {
  const win = element.ownerDocument.defaultView;
  element.classList.add("hilo-marquee");
  let frame = 0;
  let delay: ReturnType<typeof setTimeout> | undefined;

  const room = () => Math.max(0, element.scrollWidth - element.clientWidth);
  /** Which edges are cut: the fade goes there. */
  const mark = () => {
    const max = room();
    const at = element.scrollLeft;
    const edges = max <= 1 ? "" : at <= 1 ? "end" : at >= max - 1 ? "start" : "both";
    if (edges) {
      if (element.dataset.overflow !== edges) element.dataset.overflow = edges;
    } else if (element.dataset.overflow !== undefined) delete element.dataset.overflow;
  };
  const stop = () => {
    if (frame) win?.cancelAnimationFrame?.(frame);
    frame = 0;
    clearTimeout(delay);
    delay = undefined;
  };
  /** Moves `scrollLeft` to `target` over `ms`, eased at both ends. */
  const glide = (target: number, ms: number) => {
    stop();
    const from = element.scrollLeft;
    const distance = target - from;
    if (Math.abs(distance) < 1 || !win?.requestAnimationFrame) {
      element.scrollLeft = target;
      mark();
      return;
    }
    const start = win.performance.now();
    const step = (now: number) => {
      const t = Math.min(1, (now - start) / ms);
      const eased = t < 0.5 ? 2 * t * t : 1 - (-2 * t + 2) ** 2 / 2;
      element.scrollLeft = from + distance * eased;
      mark();
      frame = t < 1 ? win.requestAnimationFrame(step) : 0;
    };
    frame = win.requestAnimationFrame(step);
  };

  const enter = () => {
    const max = room();
    if (max <= 1) return;
    stop();
    // Time to read the hidden part at a steady pace, never a jolt for a few letters.
    delay = setTimeout(() => glide(max, Math.max(700, (max / SPEED) * 1000)), START_DELAY_MS);
  };
  const leave = () => glide(0, RETURN_MS);
  element.addEventListener("pointerenter", enter);
  element.addEventListener("pointerleave", leave);

  const update = () => {
    stop();
    element.scrollLeft = 0;
    mark();
  };
  // A new title, or a resized panel or sidebar, changes what fits.
  const mutations =
    typeof MutationObserver === "undefined"
      ? undefined
      : new MutationObserver(() => win?.requestAnimationFrame?.(update) ?? update());
  mutations?.observe(element, { childList: true, characterData: true, subtree: true });
  const resize = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(mark);
  resize?.observe(element);
  update();

  return {
    update,
    destroy() {
      stop();
      element.removeEventListener("pointerenter", enter);
      element.removeEventListener("pointerleave", leave);
      mutations?.disconnect();
      resize?.disconnect();
      element.classList.remove("hilo-marquee");
      delete element.dataset.overflow;
    },
  };
}
