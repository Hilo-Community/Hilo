import { button } from "./dom-utils.js";
import { type ThinScrollbar, attachThinScrollbar } from "./thin-scrollbar.js";
import { UI_STRINGS } from "./ui-strings.js";

const END_THRESHOLD = 8;
const PROMPT_TOP = 24 + 64; // Top margin plus a glimpse of the preceding turn.
const UP_KEYS = new Set(["ArrowUp", "Home", "PageUp"]);
const DOWN_KEYS = new Set(["ArrowDown", "End", "PageDown", " "]);
const JUMP_TO_BOTTOM_ICON =
  '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 5v14M5 12l7 7 7-7"/></svg>';

type ReadingPosition = { row: Element; offset: number };

/** Turn anchoring and live following shared by all conversation views. */
export class ChatScroll {
  readonly element: HTMLElement;
  readonly viewport: HTMLElement;
  readonly content: HTMLElement;
  private readonly jump: HTMLButtonElement;
  private readonly spacer: HTMLElement;
  private readonly scrollbar: ThinScrollbar;
  private readonly resize: ResizeObserver | undefined;
  private readonly endObserver: IntersectionObserver | undefined;
  private endVisible = false;
  private movingDown = false;
  private mode: "end" | "turn" | "reading" = "end";
  private awaitingPrompt = false;
  private latestPrompt: HTMLElement | undefined;
  private turn: HTMLElement | undefined;
  private reading: ReadingPosition | undefined;
  private lastTop = 0;
  private lastEnd = 0;
  private hasRendered = false;

  constructor(doc: Document) {
    this.element = doc.createElement("div");
    this.element.className = "hilo-agent-thread";
    this.viewport = doc.createElement("div");
    this.viewport.className = "hilo-agent-output";
    this.viewport.tabIndex = 0;
    this.content = doc.createElement("div");
    this.content.className = "hilo-agent-thread-content";
    this.spacer = doc.createElement("div");
    this.spacer.setAttribute("aria-hidden", "true");
    this.jump = button(doc, "hilo-agent-jump-to-bottom", UI_STRINGS.agent.jumpToBottom);
    this.jump.title = UI_STRINGS.agent.jumpToBottom;
    this.jump.innerHTML = JUMP_TO_BOTTOM_ICON;
    this.jump.hidden = true;
    const sentinel = doc.createElement("div");
    sentinel.setAttribute("aria-hidden", "true");
    sentinel.style.height = "1px";
    // Keep the marker outside the reconciled message list and before the turn spacer.
    this.viewport.append(this.content, sentinel, this.spacer);
    this.element.append(this.viewport, this.jump);
    this.jump.addEventListener("click", this.onJump);
    this.viewport.addEventListener("scroll", this.readScroll, { passive: true });
    this.viewport.addEventListener("wheel", this.onWheel, { passive: true });
    this.viewport.addEventListener("touchmove", this.onTouchMove, { passive: true });
    this.viewport.addEventListener("keydown", this.onKeyDown);
    const Observer = doc.defaultView?.ResizeObserver;
    this.resize = Observer ? new Observer(this.updateLayout) : undefined;
    this.resize?.observe(this.content);
    this.resize?.observe(this.viewport);
    const EndObserver = doc.defaultView?.IntersectionObserver;
    this.endObserver = EndObserver
      ? new EndObserver(
          (entries) => {
            this.endVisible = entries.at(-1)?.isIntersecting ?? false;
            // Growth can move the marker out of view. That must not cancel live following.
            // Conversely, a marker entering view after a layout change is not user intent.
            if (
              this.mode === "reading" &&
              this.viewport.clientHeight > 0 &&
              this.movingDown &&
              this.endVisible &&
              this.naturalEnd() - this.viewport.scrollTop <= END_THRESHOLD
            ) {
              this.followEnd();
              this.updateLayout();
            }
          },
          { root: this.viewport, rootMargin: `0px 0px ${END_THRESHOLD}px 0px` },
        )
      : undefined;
    this.endObserver?.observe(sentinel);
    this.scrollbar = attachThinScrollbar(this.element, this.viewport, "y", {
      alignToScroller: true,
    });
  }

  startTurn(): void {
    this.goToEnd();
    this.awaitingPrompt = true;
  }

  goToEnd(): void {
    this.awaitingPrompt = false;
    this.mode = "end";
    this.turn = undefined;
    this.reading = undefined;
    if (this.viewport.clientHeight > 0) this.lastTop = this.viewport.scrollTop;
    this.updateLayout();
  }

  rendered(prompt: HTMLElement | undefined, canAnchorPrompt = true): void {
    let anchorChanged = false;
    if (canAnchorPrompt && this.awaitingPrompt && prompt && prompt !== this.latestPrompt) {
      this.awaitingPrompt = false;
      this.mode = "turn";
      this.turn = prompt;
      anchorChanged = true;
    }
    this.latestPrompt = prompt;
    // Stream renders need no position write when their height stayed the same.
    // ResizeObserver handles growth, highlighting and viewport size changes before paint.
    if (!this.hasRendered || anchorChanged || !this.resize) this.updateLayout();
    this.hasRendered = true;
  }

  /** A layout rebuild can detach the viewport and reset its DOM scroll position. */
  restore(): void {
    if (this.viewport.clientHeight === 0) return;
    this.viewport.scrollTop = this.lastTop;
    this.lastTop = this.viewport.scrollTop;
    this.updateLayout();
  }

  destroy(): void {
    this.resize?.disconnect();
    this.endObserver?.disconnect();
    this.scrollbar.destroy();
    this.jump.removeEventListener("click", this.onJump);
    this.viewport.removeEventListener("scroll", this.readScroll);
    this.viewport.removeEventListener("wheel", this.onWheel);
    this.viewport.removeEventListener("touchmove", this.onTouchMove);
    this.viewport.removeEventListener("keydown", this.onKeyDown);
  }

  private readonly onJump = (): void => {
    this.viewport.focus({ preventScroll: true });
    this.goToEnd();
  };

  private readonly onWheel = (event: WheelEvent): void => {
    if (event.defaultPrevented) return;
    if (event.deltaY < 0 || (event.deltaY > 0 && this.mode === "turn")) this.pause();
  };

  private readonly onTouchMove = (): void => {
    if (this.mode === "turn") this.pause();
  };

  private readonly onKeyDown = (event: KeyboardEvent): void => {
    if (event.target !== this.viewport || event.defaultPrevented) return;
    if (UP_KEYS.has(event.key) || (this.mode === "turn" && DOWN_KEYS.has(event.key))) this.pause();
  };

  private readonly pause = (): void => {
    this.awaitingPrompt = false;
    this.mode = "reading";
    this.movingDown = false;
    this.captureReadingPosition();
  };

  private readonly readScroll = (): void => {
    const { clientHeight, scrollHeight, scrollTop } = this.viewport;
    if (clientHeight === 0) return;
    const maxTop = Math.max(0, scrollHeight - clientHeight);
    const top = Math.max(0, Math.min(scrollTop, maxTop));
    const end = this.naturalEnd();
    // At the end, subpixel layout/clamping and the one-pixel marker can produce
    // a small upward scroll event without any user action. Wheel/keyboard intent
    // still pauses immediately, even within this tolerance.
    const movedUp = top < this.lastTop && end - top > END_THRESHOLD;
    const movedDown = top > this.lastTop;
    if (movedDown) this.movingDown = true;
    const reachedPreviousEnd =
      this.lastEnd > 0 && end > this.lastEnd && Math.abs(top - this.lastEnd) <= END_THRESHOLD;
    if (movedUp) this.pause();
    // IntersectionObserver runs asynchronously: do not wait for its flag when the
    // user has just reached the end. New text may arrive before that notification.
    if (movedDown && (end - top <= END_THRESHOLD || reachedPreviousEnd)) {
      this.followEnd();
    } else if (this.mode === "reading" && top !== this.lastTop) {
      this.captureReadingPosition();
    }
    this.lastTop = top;
    this.lastEnd = end;
    this.jump.hidden = end - top <= END_THRESHOLD;
  };

  private followEnd(): void {
    this.mode = "end";
    this.turn = undefined;
    this.reading = undefined;
    this.movingDown = false;
    this.spacer.style.height = "0px";
  }

  private readonly updateLayout = (): void => {
    const { clientHeight, scrollTop } = this.viewport;
    if (clientHeight === 0) return;
    // A user/scrollbar move can precede its scroll event in either direction.
    // A downward move must update the reading anchor too, or we undo it below.
    // Ignore upward clamping at the new bottom when content shrinks.
    if (
      scrollTop > this.lastTop ||
      (scrollTop < this.lastTop &&
        (this.mode === "reading" || this.naturalEnd() - scrollTop > END_THRESHOLD))
    ) {
      this.readScroll();
    }

    const viewportTop = this.viewport.getBoundingClientRect().top + this.viewport.clientTop;
    const contentEnd = this.content.getBoundingClientRect().bottom - viewportTop + scrollTop;
    const end = Math.max(0, contentEnd - clientHeight);
    const turnTop =
      this.turn?.parentElement === this.content
        ? Math.max(0, this.turn.getBoundingClientRect().top - viewportTop + scrollTop - PROMPT_TOP)
        : undefined;
    const reserve = turnTop === undefined ? 0 : Math.max(0, turnTop + clientHeight - contentEnd);
    this.spacer.style.height = `${Math.ceil(reserve)}px`;

    if (this.mode === "turn" && (turnTop === undefined || reserve === 0)) {
      this.mode = "end";
      this.turn = undefined;
    }
    if (this.mode === "end") this.viewport.scrollTop = end;
    if (this.mode === "turn" && turnTop !== undefined) this.viewport.scrollTop = turnTop;
    if (this.mode === "reading" && this.reading?.row.parentElement === this.content) {
      const currentOffset = this.reading.row.getBoundingClientRect().top - viewportTop;
      this.viewport.scrollTop += currentOffset - this.reading.offset;
    }

    this.lastTop = this.viewport.scrollTop;
    this.lastEnd = end;
    this.jump.hidden = end - this.lastTop <= END_THRESHOLD;
    this.scrollbar.update();
    if (this.mode === "reading") this.captureReadingPosition();
  };

  private naturalEnd(): number {
    const { clientHeight, clientTop, scrollTop } = this.viewport;
    const bottom = this.content.getBoundingClientRect().bottom;
    const top = this.viewport.getBoundingClientRect().top + clientTop;
    return Math.max(0, bottom - top + scrollTop - clientHeight);
  }

  private captureReadingPosition(): void {
    const top = this.viewport.getBoundingClientRect().top + this.viewport.clientTop;
    const rows = this.content.children;
    // Find the first visible row without walking the history on each scroll event.
    let first = 0;
    let last = rows.length;
    while (first < last) {
      const middle = Math.floor((first + last) / 2);
      const row = rows[middle];
      if (row && row.getBoundingClientRect().bottom > top) last = middle;
      else first = middle + 1;
    }
    const row = rows[first];
    this.reading = row ? { row, offset: row.getBoundingClientRect().top - top } : undefined;
  }
}
