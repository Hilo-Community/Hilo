/** Reading speed in CSS pixels per second. */
const SPEED = 45;

export interface Marquee {
  /** Re-measure when the text or available width changes. */
  update(): void;
  destroy(): void;
}

export function attachMarquee(viewport: HTMLElement, text: HTMLElement): Marquee {
  viewport.classList.add("hilo-marquee");
  text.classList.add("hilo-marquee-text");
  viewport.append(text);

  const update = () => {
    const distance = Math.max(0, text.scrollWidth - viewport.clientWidth);
    if (distance > 1) {
      viewport.dataset.overflow = "end";
      viewport.style.setProperty("--marquee-offset", `-${distance}px`);
      viewport.style.setProperty(
        "--marquee-duration",
        `${Math.max(300, (distance / SPEED) * 1000)}ms`,
      );
    } else {
      delete viewport.dataset.overflow;
      viewport.style.removeProperty("--marquee-offset");
      viewport.style.removeProperty("--marquee-duration");
    }
  };

  const resize = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(update);
  resize?.observe(viewport);
  resize?.observe(text);
  update();

  return {
    update,
    destroy() {
      resize?.disconnect();
      viewport.classList.remove("hilo-marquee");
      text.classList.remove("hilo-marquee-text");
      delete viewport.dataset.overflow;
      viewport.style.removeProperty("--marquee-offset");
      viewport.style.removeProperty("--marquee-duration");
    },
  };
}
