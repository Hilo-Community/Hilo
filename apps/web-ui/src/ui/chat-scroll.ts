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
  private lastNaturalEnd = 0;
  private busyFloor = 0;
  private touchY: number | undefined;
  private scrollbarDragging = false;
  private hasRendered = false;

  constructor(private readonly doc: Document) {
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
    this.content.addEventListener("click", this.onContentClick, true);
    this.element.addEventListener("pointerdown", this.onElementPointerDown, true);
    this.viewport.addEventListener("scroll", this.readScroll, { passive: true });
    this.viewport.addEventListener("wheel", this.onWheel, { passive: true });
    this.viewport.addEventListener("touchstart", this.onTouchStart, { passive: true });
    this.viewport.addEventListener("touchmove", this.onTouchMove, { passive: true });
    this.viewport.addEventListener("keydown", this.onKeyDown);
    const Observer = doc.defaultView?.ResizeObserver;
    this.resize = Observer ? new Observer(() => this.updateLayout()) : undefined;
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
    this.busyFloor = 0;
    if (this.viewport.clientHeight > 0) this.lastTop = this.viewport.scrollTop;
    this.updateLayout();
  }

  rendered(prompt: HTMLElement | undefined, canAnchorPrompt = true): void {
    let anchorChanged = false;
    if (canAnchorPrompt && this.awaitingPrompt && prompt && prompt !== this.latestPrompt) {
      this.awaitingPrompt = false;
      this.mode = "turn";
      this.turn = prompt;
      this.busyFloor = 0;
      anchorChanged = true;
    }
    this.latestPrompt = prompt;
    const clamped = this.content.hasAttribute("data-clamped");
    if (clamped) delete this.content.dataset.clamped;
    const busyEnded = !this.isBusy() && this.busyFloor > 0;
    // Stream renders need no position write when their height stayed the same.
    // ResizeObserver handles growth, highlighting and viewport size changes before paint.
    if (!this.hasRendered || anchorChanged || clamped || busyEnded || !this.resize) {
      this.updateLayout(clamped);
    }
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
    this.stopScrollbarDrag();
    this.resize?.disconnect();
    this.endObserver?.disconnect();
    this.scrollbar.destroy();
    this.jump.removeEventListener("click", this.onJump);
    this.content.removeEventListener("click", this.onContentClick, true);
    this.element.removeEventListener("pointerdown", this.onElementPointerDown, true);
    this.viewport.removeEventListener("scroll", this.readScroll);
    this.viewport.removeEventListener("wheel", this.onWheel);
    this.viewport.removeEventListener("touchstart", this.onTouchStart);
    this.viewport.removeEventListener("touchmove", this.onTouchMove);
    this.viewport.removeEventListener("keydown", this.onKeyDown);
  }

  private isBusy(): boolean {
    return this.content.hasAttribute("data-busy");
  }

  private readonly onJump = (): void => {
    this.viewport.focus({ preventScroll: true });
    this.goToEnd();
  };

  /**
   * Keeps a clicked disclosure header stationary in the viewport across expand/collapse
   * and prevents live streaming from scrolling a manually opened card away.
   */
  private readonly onContentClick = (event: MouseEvent): void => {
    if (event.defaultPrevented || this.viewport.clientHeight === 0) return;
    const target = event.target instanceof Element ? event.target : null;
    const toggle = target?.closest("[aria-expanded]");
    if (!toggle || !this.content.contains(toggle)) return;
    if (toggle instanceof HTMLButtonElement && toggle.disabled) return;
    const wasExpanded = toggle.getAttribute("aria-expanded") === "true";
    const viewportTop = this.viewport.getBoundingClientRect().top + this.viewport.clientTop;
    const offset = toggle.getBoundingClientRect().top - viewportTop;
    if (this.mode === "reading") {
      this.reading = { row: toggle, offset };
      return;
    }
    if (wasExpanded) {
      this.busyFloor = 0;
      return;
    }
    this.awaitingPrompt = false;
    this.mode = "reading";
    this.turn = undefined;
    this.movingDown = false;
    this.reading = { row: toggle, offset };
    this.busyFloor = Math.min(this.busyFloor, this.viewport.scrollTop + this.viewport.clientHeight);
  };

  private readonly onElementPointerDown = (event: Event): void => {
    const target = event.target instanceof Element ? event.target : null;
    if (!target?.closest(".hilo-thin-scrollbar")) return;
    this.scrollbarDragging = true;
    if (this.mode === "turn") this.pause();
    const win = this.doc.defaultView;
    win?.addEventListener("pointerup", this.stopScrollbarDrag, true);
    win?.addEventListener("pointercancel", this.stopScrollbarDrag, true);
  };

  private readonly stopScrollbarDrag = (): void => {
    if (!this.scrollbarDragging) return;
    this.scrollbarDragging = false;
    const win = this.doc.defaultView;
    win?.removeEventListener("pointerup", this.stopScrollbarDrag, true);
    win?.removeEventListener("pointercancel", this.stopScrollbarDrag, true);
  };

  private readonly onWheel = (event: WheelEvent): void => {
    if (event.defaultPrevented) return;
    if (event.deltaY < 0 || (event.deltaY > 0 && this.mode === "turn")) this.pause();
  };

  private readonly onTouchStart = (event: TouchEvent): void => {
    this.touchY = event.touches?.[0]?.clientY;
  };

  private readonly onTouchMove = (event: TouchEvent): void => {
    if (this.mode === "turn") {
      this.pause();
      return;
    }
    const y = event.touches?.[0]?.clientY;
    if (y !== undefined && this.touchY !== undefined && y > this.touchY + 2) {
      this.pause();
    }
    if (y !== undefined) this.touchY = y;
  };

  private readonly onKeyDown = (event: KeyboardEvent): void => {
    if (event.target !== this.viewport || event.defaultPrevented) return;
    if (UP_KEYS.has(event.key) || (this.mode === "turn" && DOWN_KEYS.has(event.key))) this.pause();
  };

  private readonly pause = (): void => {
    this.awaitingPrompt = false;
    this.mode = "reading";
    this.movingDown = false;
    if (this.viewport.clientHeight > 0 && this.busyFloor > 0) {
      this.busyFloor = Math.min(
        this.busyFloor,
        this.viewport.scrollTop + this.viewport.clientHeight,
      );
    }
    this.captureReadingPosition();
  };

  private readonly readScroll = (): void => {
    const { clientHeight, scrollHeight, scrollTop } = this.viewport;
    if (clientHeight === 0) return;
    const maxTop = Math.max(0, scrollHeight - clientHeight);
    const top = Math.max(0, Math.min(scrollTop, maxTop));
    const naturalEnd = this.naturalEnd();
    const end = Math.max(naturalEnd, this.busyFloor - clientHeight);
    // An automatic tool or work-group fold can shrink content and clamp scrollTop upward
    // before new output grows in the same turn; only user/scrollbar movement should pause.
    const shrank =
      this.mode !== "reading" && !this.scrollbarDragging && naturalEnd < this.lastNaturalEnd - 0.5;
    // At the end, subpixel layout/clamping and the one-pixel marker can produce
    // a small upward scroll event without any user action. Wheel/keyboard intent
    // still pauses immediately, even within this tolerance.
    const movedUp = !shrank && top < this.lastTop && end - top > END_THRESHOLD;
    const movedDown = top > this.lastTop;
    this.movingDown = movedDown;
    const reachedPreviousEnd =
      this.lastEnd > 0 && end > this.lastEnd && Math.abs(top - this.lastEnd) <= END_THRESHOLD;
    if (movedUp) this.pause();
    if (this.mode === "reading" && this.busyFloor > 0) {
      const capped = Math.min(
        this.busyFloor,
        Math.max(naturalEnd + clientHeight, top + clientHeight),
      );
      if (capped !== this.busyFloor) {
        this.busyFloor = capped;
        const reserve = this.turn ? 0 : Math.max(0, this.busyFloor - (naturalEnd + clientHeight));
        this.spacer.style.height = `${Math.ceil(reserve)}px`;
      }
    }
    // IntersectionObserver runs asynchronously: do not wait for its flag when the
    // user has just reached the end. New text may arrive before that notification.
    if (movedDown && (naturalEnd - top <= END_THRESHOLD || reachedPreviousEnd)) {
      this.followEnd();
    } else if (this.mode === "reading" && top !== this.lastTop) {
      this.captureReadingPosition();
    }
    this.lastTop = top;
    this.lastEnd = Math.max(naturalEnd, this.busyFloor - clientHeight);
    this.lastNaturalEnd = naturalEnd;
    this.jump.hidden = naturalEnd - top <= END_THRESHOLD;
  };

  private followEnd(): void {
    this.mode = "end";
    this.turn = undefined;
    this.reading = undefined;
    this.movingDown = false;
    this.busyFloor = 0;
    this.spacer.style.height = "0px";
  }

  private readonly updateLayout = (ignoreUpwardClamp = false): void => {
    const { clientHeight, scrollTop } = this.viewport;
    if (clientHeight === 0) return;
    const preEnd = Math.max(this.naturalEnd(), this.busyFloor - clientHeight);
    // A user/scrollbar move can precede its scroll event in either direction.
    // A downward move must update the reading anchor too, or we undo it below.
    // Ignore upward clamping at the new bottom when content shrinks synchronously.
    if (
      !ignoreUpwardClamp &&
      (scrollTop > this.lastTop ||
        (scrollTop < this.lastTop &&
          (this.mode === "reading" || preEnd - scrollTop > END_THRESHOLD)))
    ) {
      this.readScroll();
    }

    const viewportTop = this.viewport.getBoundingClientRect().top + this.viewport.clientTop;
    const contentEnd = this.content.getBoundingClientRect().bottom - viewportTop + scrollTop;
    const naturalEnd = Math.max(0, contentEnd - clientHeight);
    if (naturalEnd < this.lastNaturalEnd - 0.5) this.movingDown = false;

    const turnTop =
      this.turn?.parentElement === this.content
        ? Math.max(0, this.turn.getBoundingClientRect().top - viewportTop + scrollTop - PROMPT_TOP)
        : undefined;
    const turnReserve =
      turnTop === undefined ? 0 : Math.max(0, turnTop + clientHeight - contentEnd);

    if (!this.content.childElementCount) {
      this.busyFloor = 0;
    } else if (!this.isBusy()) {
      if (this.mode === "end") this.busyFloor = 0;
      else if (this.busyFloor > 0) {
        this.busyFloor = Math.min(this.busyFloor, Math.max(contentEnd, scrollTop + clientHeight));
      }
    } else if (this.mode === "end" && turnReserve === 0) {
      if (contentEnd >= this.busyFloor) this.busyFloor = contentEnd;
      else {
        this.busyFloor = contentEnd + Math.min(clientHeight, this.busyFloor - contentEnd);
      }
    } else if (this.mode === "reading" && this.busyFloor > 0) {
      this.busyFloor = Math.min(this.busyFloor, Math.max(contentEnd, scrollTop + clientHeight));
    }

    const busyReserve = turnReserve > 0 ? 0 : Math.max(0, this.busyFloor - contentEnd);
    const reserve = Math.max(turnReserve, busyReserve);
    this.spacer.style.height = `${Math.ceil(reserve)}px`;
    const end = Math.max(0, contentEnd + busyReserve - clientHeight);

    if (this.mode === "turn" && (turnTop === undefined || turnReserve === 0)) {
      this.mode = "end";
      this.turn = undefined;
    }
    if (this.mode === "end") this.viewport.scrollTop = end;
    if (this.mode === "turn" && turnTop !== undefined) this.viewport.scrollTop = turnTop;
    if (this.mode === "reading" && this.reading && this.content.contains(this.reading.row)) {
      const closed = this.findClosedDisclosureAncestor(this.reading.row);
      if (closed) {
        const closedTop = closed.getBoundingClientRect().top - viewportTop;
        if (closedTop < 0) this.viewport.scrollTop += closedTop;
        const fallback = closed.nextElementSibling ?? closed;
        this.reading = {
          row: fallback,
          offset: fallback.getBoundingClientRect().top - viewportTop,
        };
      } else {
        const currentOffset = this.reading.row.getBoundingClientRect().top - viewportTop;
        this.viewport.scrollTop += currentOffset - this.reading.offset;
      }
    }

    this.lastTop = this.viewport.scrollTop;
    this.lastEnd = end;
    this.lastNaturalEnd = naturalEnd;
    this.jump.hidden = naturalEnd - this.lastTop <= END_THRESHOLD;
    this.scrollbar.update();
    if (this.mode === "reading") {
      if (this.reading && this.content.contains(this.reading.row)) {
        this.reading.offset = this.reading.row.getBoundingClientRect().top - viewportTop;
      } else {
        this.captureReadingPosition();
      }
    }
  };

  private findClosedDisclosureAncestor(node: Element): Element | undefined {
    let current = node.parentElement;
    while (current && current !== this.content) {
      if (
        current.classList.contains("hilo-agent-card-disclosure") &&
        current.parentElement?.getAttribute("data-open") === "false"
      ) {
        return current.parentElement;
      }
      current = current.parentElement;
    }
    return undefined;
  }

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
    if (!row) {
      this.reading = undefined;
      return;
    }
    const rect = row.getBoundingClientRect();
    // If an open card's header is already above the viewport, anchor on the visible content
    // below or inside it so an automatic fold does not yank unread text upward.
    if (rect.top < top && row.getAttribute("data-open") === "true") {
      if (row.nextElementSibling && rect.bottom < top + this.viewport.clientHeight) {
        const next = row.nextElementSibling;
        this.reading = { row: next, offset: next.getBoundingClientRect().top - top };
        return;
      }
      if (row.classList.contains("hilo-agent-work")) {
        const body = row.querySelector(
          ":scope > .hilo-agent-card-disclosure .hilo-agent-card-body",
        );
        if (body) {
          for (const child of Array.from(body.children)) {
            const childRect = child.getBoundingClientRect();
            if (childRect.bottom > top) {
              this.reading = { row: child, offset: childRect.top - top };
              return;
            }
          }
        }
      }
    }
    this.reading = { row, offset: rect.top - top };
  }
}
