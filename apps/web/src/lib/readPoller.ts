/** A single read and a single next timer, shared by polling, visibility and manual refresh. */
export class ReadPoller {
  private flight?: Promise<void>;
  private controller?: AbortController;
  private timer?: ReturnType<typeof setTimeout>;
  private closed = false;
  private paused = false;
  private invalidated = false;
  constructor(private read: (signal: AbortSignal) => Promise<void>, private interval: () => number,
    private visibility: Pick<Document, "hidden" | "addEventListener" | "removeEventListener"> = document) {
    visibility.addEventListener("visibilitychange", this.onVisibility);
  }
  private onVisibility = () => {
    clearTimeout(this.timer);
    if (this.visibility.hidden) this.controller?.abort();
    else this.invalidate();
  };
  /** Changes observed during a read require exactly one subsequent fresh read. */
  invalidate = () => {
    if (this.closed || this.paused) return;
    this.invalidated = true;
    if (!this.flight) void this.refresh();
  };
  refresh = (): Promise<void> => {
    if (this.closed || this.paused || this.visibility.hidden) return Promise.resolve();
    if (this.flight) return this.flight;
    this.invalidated = false;
    clearTimeout(this.timer);
    const controller = new AbortController();
    this.controller = controller;
    this.flight = Promise.resolve().then(() => {
      if (!controller.signal.aborted) return this.read(controller.signal);
    }).catch(() => { /* The read owns its error UI; rejected reads still schedule recovery. */ }).finally(() => {
      this.flight = undefined;
      if (!this.closed && !this.paused && !this.visibility.hidden) this.timer = setTimeout(() => void this.refresh(), this.invalidated ? 0 : this.interval());
    });
    return this.flight;
  };
  pause() { this.paused = true; clearTimeout(this.timer); this.controller?.abort(); }
  async resume() {
    // Pairing changes credentials: never reuse a read started before the mutation.
    await this.flight;
    this.paused = false;
    await this.refresh();
  }
  dispose() {
    this.closed = true;
    this.pause();
    this.visibility.removeEventListener("visibilitychange", this.onVisibility);
  }
}
