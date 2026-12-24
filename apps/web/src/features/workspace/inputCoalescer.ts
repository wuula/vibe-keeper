export const INPUT_COALESCE_MS = 12;
export const INPUT_COALESCE_MAX_BYTES = 16 * 1024;

/**
 * Merges rapid text input into a short window before handing it to the transport.
 * The caller owns delivery, ordering, and safety guards; this helper only batches.
 */
export class InputCoalescer {
  private pending = "";
  private timer: ReturnType<typeof setTimeout> | undefined;

  constructor(
    private readonly deliver: (text: string) => void,
    private readonly delayMs: number = INPUT_COALESCE_MS,
    private readonly maxBytes: number = INPUT_COALESCE_MAX_BYTES,
  ) {}

  push(text: string): void {
    if (!text) return;
    if (byteLength(this.pending) + byteLength(text) > this.maxBytes) {
      this.flush();
    }
    this.pending += text;
    if (byteLength(this.pending) >= this.maxBytes) { this.flush(); return; }
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.flush(), this.delayMs);
  }

  flush(): void {
    clearTimeout(this.timer);
    this.timer = undefined;
    const text = this.pending;
    this.pending = "";
    if (text) this.deliver(text);
  }

  pendingText(): string {
    return this.pending;
  }

  clear(): void {
    clearTimeout(this.timer);
    this.timer = undefined;
    this.pending = "";
  }
}

function byteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}
