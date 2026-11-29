/**
 * How a conversation scrolls while an answer is written.
 *
 * Measures (all in px, read from the scroller):
 *   H = scrollHeight, V = clientHeight, S = scrollTop,
 *   R = the room this class adds under the content (bottom padding, `--chat-room`),
 *   M = a fixed margin after the last message (CSS), already part of H.
 * The content, margin included, ends at H − R, so its end is in view at E = H − R − V.
 *
 * One target, T, is where the view goes while it follows:
 *   no sent message held:      T = E                (the end, with its margin above the composer)
 *   a sent message at A held:  T = max(A, E)        (the message at the top until the answer
 *                                                    reaches past the view, then the end)
 * T moves continuously from A to E, so the hand-over never jumps.
 *
 * The room: while a message is held, R = max(0, A + V − (H − R)), exactly what lets the view
 * reach A and not a pixel more. The furthest the reader can scroll is then H − V = A: there is
 * no extra room from the sent message to scroll into. As the answer
 * grows, R shrinks by as much, so H stays the same and nothing moves. Once the content alone
 * reaches a view past the message, the message is let go; then E ≥ A.
 * While a response streams, R also includes spare room below T. A transient shrink
 * consumes that room instead of letting the browser pull the current scroll position back.
 *
 * The reader always wins: while they scroll (wheel, trackpad, touch, dragging the scrollbar)
 * and for a moment after, the view is never moved. Scrolling up stops the following at once.
 * When they stop, the view follows again only if they left it within reach of T (|T − S| ≤ 24);
 * otherwise it stays where they put it.
 */

/** Space kept above a sent message held at the top. */
const TOP_GAP = 12;
/** Within this distance of the target, the reader is "at the end". */
const SLACK = 24;
/** After the last input of the reader, how long their scrolling still counts as theirs. */
const INPUT_GRACE_MS = 250;
/** Growth up to this many px (a few new lines) is followed smoothly; more is placed at once. */
const CHASE_MAX = 120;
/** Each frame the view covers this share of what is left to the end. */
const CHASE_RATE = 0.25;
/** Allow transient Markdown reflows and tool card folds without the browser clamping scrollTop. */
const STREAM_RESERVE = 240;
/** How long our own smooth scroll lasts; nothing else moves the view meanwhile. */
const OWN_SCROLL_MS = 450;

export interface ChatScrollOptions {
  /** The elements that are the reader's own messages. */
  userMessages: string;
  now?: () => number;
  frame?: (callback: () => void) => void;
  /** Runs `callback` after `ms`; lets tests drive time. */
  later?: (callback: () => void, ms: number) => void;
}

export class ChatScroll {
  /** Following T. False once the reader scrolled away from it. */
  private follow = true;
  /** Where the sent message held at the top starts (A + TOP_GAP), or null. */
  private anchor: HTMLElement | null = null;
  /** The next new message of the reader is to be held at the top. */
  private pinNext = false;
  private knownUserMessages = 0;
  private room = 0;
  private streaming = false;
  private disposed = false;
  /** Until when input of the reader counts as ongoing. */
  private inputUntil = 0;
  /** The reader is holding the scrollbar. */
  private dragging = false;
  /** The reader scrolled: once they stop, decide whether they left the view at the end. */
  private settling = false;
  private ownUntil = 0;
  private scheduled = false;
  /** A frame is moving the view toward the end, a little at a time. */
  private chasing = false;
  private readonly observer: MutationObserver | undefined;
  private readonly resize: ResizeObserver | undefined;
  private readonly now: () => number;
  private readonly frame: (callback: () => void) => void;
  private readonly later: (callback: () => void, ms: number) => void;
  private readonly host: HTMLElement;

  constructor(
    private readonly scroller: HTMLElement,
    private readonly options: ChatScrollOptions,
  ) {
    this.now = options.now ?? (() => performance.now());
    const win = scroller.ownerDocument.defaultView;
    this.frame =
      options.frame ??
      ((callback) =>
        win?.requestAnimationFrame ? win.requestAnimationFrame(callback) : callback());
    this.later = options.later ?? ((callback, ms) => setTimeout(callback, ms));
    this.knownUserMessages = scroller.querySelectorAll(options.userMessages).length;
    // The overlay scrollbar is drawn beside the scroller, in its parent.
    this.host = scroller.parentElement ?? scroller;
    scroller.addEventListener("scroll", this.onScroll, { passive: true });
    scroller.addEventListener("wheel", this.onWheel, { passive: true });
    for (const type of ["touchstart", "touchmove"] as const)
      scroller.addEventListener(type, this.onInput, { passive: true });
    scroller.addEventListener("keydown", this.onKey);
    scroller.addEventListener("click", this.onDisclosure, true);
    this.host.addEventListener("pointerdown", this.onPointerDown, true);
    scroller.ownerDocument.addEventListener("pointerup", this.onPointerUp, true);
    // Sizes are watched block by block, not only the scroller: a card folding or opening
    // (an animation, no DOM change) moves the end too. The callback runs after layout and
    // before paint, so the view is placed in the same frame the content grew in, never one
    // frame late (which reads as the text jumping up and back).
    if (typeof ResizeObserver !== "undefined") {
      this.resize = new ResizeObserver(() => this.update());
      this.resize.observe(scroller);
      for (const child of scroller.children) this.resize.observe(child);
    }
    if (typeof MutationObserver !== "undefined") {
      this.observer = new MutationObserver((records) => {
        for (const record of records) {
          if (record.target !== scroller) continue;
          for (const node of record.addedNodes)
            if (node instanceof Element) this.resize?.observe(node);
          for (const node of record.removedNodes)
            if (node instanceof Element) this.resize?.unobserve(node);
        }
        this.schedule();
      });
      this.observer.observe(scroller, { childList: true, subtree: true, characterData: true });
    }
    // A conversation opens at its end.
    this.schedule();
  }

  /** The reader is sending a message: hold it at the top once it is on screen. */
  sending(): void {
    this.pinNext = true;
    this.follow = true;
  }

  /** Reserve room before streaming content changes size, without moving the viewport. */
  setStreaming(active: boolean): void {
    if (active === this.streaming) return;
    this.streaming = active;
    const reserve = this.streamReserve();
    if (reserve > 0) this.setRoom(this.room + reserve);
    this.schedule();
  }

  /** Re-measure and place the view (also done by itself whenever the conversation changes). */
  update(): void {
    if (this.disposed) return;
    this.scheduled = false;
    const users = this.scroller.querySelectorAll<HTMLElement>(this.options.userMessages);
    if (users.length > this.knownUserMessages && this.pinNext) {
      this.pinNext = false;
      this.anchor = users[users.length - 1] ?? null;
      if (this.anchor) {
        this.fitRoom();
        this.glide(this.anchorTop());
      }
    }
    this.knownUserMessages = users.length;
    if (this.anchor && !this.anchor.isConnected) this.anchor = null;

    if (this.settling && !this.readerActive()) {
      // They stopped: the view follows again only if they left it within reach of the end.
      this.settling = false;
      this.follow = this.target() - this.scroller.scrollTop <= SLACK;
    }
    this.fitRoom();
    if (this.follow && !this.readerActive() && this.now() >= this.ownUntil) {
      const target = this.target();
      // Left below the end, in the empty room: glide back rather than snap.
      const gap = target - this.scroller.scrollTop;
      if (gap < 0 && this.streaming) return;
      if (-gap > SLACK) this.glide(target);
      // A new line of the answer: slide up to it over a few frames instead of jumping a line
      // at a time (the new line appears in the margin above the composer meanwhile).
      else if (gap > 1 && gap <= CHASE_MAX) this.chase();
      else this.place(target);
    }
  }

  destroy(): void {
    this.disposed = true;
    this.scroller.removeEventListener("scroll", this.onScroll);
    this.scroller.removeEventListener("wheel", this.onWheel);
    for (const type of ["touchstart", "touchmove"] as const)
      this.scroller.removeEventListener(type, this.onInput);
    this.scroller.removeEventListener("keydown", this.onKey);
    this.scroller.removeEventListener("click", this.onDisclosure, true);
    this.host.removeEventListener("pointerdown", this.onPointerDown, true);
    this.scroller.ownerDocument.removeEventListener("pointerup", this.onPointerUp, true);
    this.observer?.disconnect();
    this.resize?.disconnect();
    this.setRoom(0);
  }

  /** T: the end of the content, or the held message while the answer is shorter than a view. */
  private target(): number {
    const end = Math.max(0, this.scroller.scrollHeight - this.room - this.scroller.clientHeight);
    return this.anchor ? Math.max(this.anchorTop(), end) : end;
  }

  private readerActive(): boolean {
    return this.dragging || this.now() < this.inputUntil;
  }

  private schedule(): void {
    if (this.scheduled || this.disposed) return;
    this.scheduled = true;
    this.frame(() => this.update());
  }

  /**
   * The reader moved the view away from the end. Scroll events come once a frame, sometimes
   * after the input that caused them, so they can only stop the following; whether it starts
   * again is decided when the reader stops (see `update`).
   */
  private readonly onScroll = (): void => {
    if (this.readerActive() && this.target() - this.scroller.scrollTop > SLACK) this.follow = false;
  };

  private readonly onWheel = (event: Event): void => {
    // Up is always away from the end: stop following at once, whatever the frame timing.
    if ((event as WheelEvent).deltaY < 0) this.follow = false;
    this.onInput();
  };

  private readonly onInput = (): void => {
    this.settling = true;
    this.inputUntil = this.now() + INPUT_GRACE_MS;
    this.cancelGlide();
    // When their input ends, the view settles (follows again if they left it at the end).
    this.later(() => this.schedule(), INPUT_GRACE_MS + 16);
  };

  private readonly onKey = (event: KeyboardEvent): void => {
    if (["ArrowUp", "PageUp", "Home"].includes(event.key)) this.follow = false;
    if (["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "].includes(event.key))
      this.onInput();
  };

  private readonly onDisclosure = (event: MouseEvent): void => {
    const target = event.target as Element | null;
    if (!target?.closest?.("button[aria-expanded], details > summary")) return;
    // Capture before the disclosure changes height. Its resize is a reader action, even if
    // the reader happened to be at the end when they clicked. Wheel/drag or a send can resume.
    this.follow = false;
    this.settling = false;
    this.cancelGlide();
  };

  private cancelGlide(): void {
    if (this.now() < this.ownUntil) {
      this.scroller.scrollTo({ top: this.scroller.scrollTop, behavior: "instant" });
      this.ownUntil = 0;
    }
  }

  private readonly onPointerDown = (event: Event): void => {
    const target = event.target as Element | null;
    if (target?.closest?.(".hilo-thin-scrollbar")) {
      this.dragging = true;
      this.onInput();
    }
  };

  private readonly onPointerUp = (): void => {
    if (!this.dragging) return;
    this.dragging = false;
    this.onInput();
  };

  /** Moves the view toward T a share of the way each frame, until it is there. */
  private chase(): void {
    if (this.chasing) return;
    this.chasing = true;
    const step = () => {
      this.chasing = false;
      // The reader, or our own glide, has the view: stop here.
      if (this.disposed || !this.follow || this.readerActive() || this.now() < this.ownUntil)
        return;
      const target = Math.max(0, Math.round(this.target()));
      const gap = target - this.scroller.scrollTop;
      if (gap <= 1) {
        if (gap >= 0 || !this.streaming) this.place(target);
        return;
      }
      this.scroller.scrollTop += Math.max(1, Math.ceil(gap * CHASE_RATE));
      this.chasing = true;
      this.frame(step);
    };
    this.frame(step);
  }

  /** Puts the view at `top` at once (only small, continuous moves happen this way). */
  private place(top: number): void {
    const target = Math.max(0, Math.round(top));
    if (Math.abs(this.scroller.scrollTop - target) >= 1) this.scroller.scrollTop = target;
  }

  /** Moves the view to `top` smoothly: bringing a sent message up. */
  private glide(top: number): void {
    const target = Math.max(0, Math.round(top));
    if (typeof this.scroller.scrollTo !== "function") {
      this.place(target);
      return;
    }
    this.ownUntil = this.now() + OWN_SCROLL_MS;
    this.scroller.scrollTo({ top: target, behavior: "smooth" });
    // Wherever the glide got to, the next update puts the view exactly in place.
    this.later(() => this.schedule(), OWN_SCROLL_MS + 16);
  }

  /** A: where the view starts with the held message at the top. */
  private anchorTop(): number {
    if (!this.anchor) return 0;
    const scrollerTop = this.scroller.getBoundingClientRect().top;
    const top = this.anchor.getBoundingClientRect().top - scrollerTop + this.scroller.scrollTop;
    return Math.max(0, top - TOP_GAP);
  }

  private streamReserve(): number {
    return this.streaming && this.follow && !this.readerActive() ? STREAM_RESERVE : 0;
  }

  /** Fits the sent message at the top and leaves enough room for streaming reflows. */
  private fitRoom(): void {
    const { scrollHeight: height, clientHeight: view } = this.scroller;
    const room = this.anchor ? this.anchorTop() + view - (height - this.room) : 0;
    if (room <= 0) this.anchor = null;
    this.setRoom(Math.max(0, room) + this.streamReserve());
  }

  private setRoom(room: number): void {
    const value = Math.max(0, Math.round(room));
    if (value === this.room) return;
    this.room = value;
    this.scroller.style.setProperty("--chat-room", `${value}px`);
  }
}
