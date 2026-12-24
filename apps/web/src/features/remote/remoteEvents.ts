import { RemoteHttpError, remoteRequest } from "./remote";

export type EventCursor = { generation: string; sequence: number };
export type EventBatch = {
  generation: string; from_sequence: number; to_sequence: number; gap: boolean;
  events: { sequence: number; kind: "sessions_changed" }[];
};

/** Strictly validate progress; a mismatched stream always requires a fresh snapshot. */
export function acceptEvents(previous: EventCursor | undefined, batch: EventBatch) {
  const validNumber = (value: number) => Number.isSafeInteger(value) && value >= 0;
  if (!batch || !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(batch.generation)
    || !validNumber(batch.from_sequence) || !validNumber(batch.to_sequence) || typeof batch.gap !== "boolean"
    || !Array.isArray(batch.events) || batch.events.length > 128) throw new Error("Invalid event batch");
  const cursor = { generation: batch.generation, sequence: batch.to_sequence };
  if (batch.gap || !previous || previous.generation !== batch.generation) return { cursor, changed: true, recover: true };
  if (batch.to_sequence < previous.sequence) return { cursor: previous, changed: true, recover: true };
  if (batch.to_sequence === previous.sequence && batch.from_sequence <= previous.sequence) return { cursor: previous, changed: false, recover: false };
  const contiguous = batch.from_sequence === previous.sequence
    && batch.to_sequence - batch.from_sequence === batch.events.length
    && batch.events.every((event, index) => event.kind === "sessions_changed" && event.sequence === batch.from_sequence + index + 1);
  return { cursor, changed: true, recover: !contiguous };
}

type Environment = {
  visibility: Pick<Document, "hidden" | "addEventListener" | "removeEventListener">;
  network: Pick<Window, "addEventListener" | "removeEventListener">;
};

/** One abortable long poll; no background work, no mutation retries. */
export class RemoteEvents {
  private cursor?: EventCursor;
  private controller?: AbortController;
  private flight?: Promise<void>;
  private timer?: ReturnType<typeof setTimeout>;
  private closed = false;
  private unsupported = false;
  private needsRecovery = true;
  private failures = 0;
  constructor(private callbacks: { invalidate: (recover: boolean) => void; live: (value: boolean) => void; unauthorized: () => void },
    private env: Environment = { visibility: document, network: window },
    private read: (path: string, signal: AbortSignal) => Promise<EventBatch> = (path, signal) => remoteRequest(path, undefined, signal)) {
    env.visibility.addEventListener("visibilitychange", this.resume);
    env.network.addEventListener("online", this.resume);
    void this.poll();
  }
  private resume = () => {
    clearTimeout(this.timer);
    this.needsRecovery = true;
    if (this.env.visibility.hidden) { this.controller?.abort(); this.callbacks.live(false); }
    else {
      // Even an old Service needs receipt recovery on foreground/online.
      this.callbacks.invalidate(true);
      if (!this.flight) void this.poll();
    }
  };
  private poll = (): Promise<void> | undefined => {
    if (this.closed || this.unsupported || this.env.visibility.hidden || this.flight) return this.flight;
    const controller = new AbortController();
    this.controller = controller;
    const query = this.cursor ? `?generation=${this.cursor.generation}&after=${this.cursor.sequence}` : "";
    this.flight = this.read(`/v1/events${query}`, controller.signal).then(batch => {
      if (this.closed || controller.signal.aborted) return;
      const accepted = acceptEvents(this.cursor, batch);
      this.cursor = accepted.cursor;
      const recover = this.needsRecovery || accepted.recover;
      this.needsRecovery = false; this.failures = 0;
      this.callbacks.live(true);
      if (accepted.changed || recover) this.callbacks.invalidate(recover);
    }).catch(reason => {
      if (this.closed || controller.signal.aborted) return;
      this.callbacks.live(false); this.needsRecovery = true; this.failures += 1;
      if (this.failures === 1 && !(reason instanceof RemoteHttpError && reason.status === 401)) this.callbacks.invalidate(true);
      if (reason instanceof RemoteHttpError && reason.status === 401) {
        this.closed = true; this.callbacks.unauthorized();
      } else if (reason instanceof RemoteHttpError && [404, 501].includes(reason.status)) this.unsupported = true;
    }).finally(() => {
      this.flight = undefined;
      if (!this.closed && !this.unsupported && !this.env.visibility.hidden) {
        this.timer = setTimeout(() => void this.poll(), this.failures ? Math.min(30_000, 1000 * 2 ** Math.min(this.failures - 1, 5)) : 100);
      }
    });
    return this.flight;
  };
  dispose() {
    this.closed = true; clearTimeout(this.timer); this.controller?.abort();
    this.env.visibility.removeEventListener("visibilitychange", this.resume);
    this.env.network.removeEventListener("online", this.resume);
    this.callbacks.live(false);
  }
}
