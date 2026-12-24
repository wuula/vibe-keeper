import type { ConversationRead } from "../../lib/model";

export type ReplyPreviewExcerpt = { role: "assistant" | "user"; text: string } | null;

function truncateExcerpt(raw: string): string {
  const text = raw.replace(/\s+/g, " ").trim();
  const chars = Array.from(text);
  return chars.length > 280 ? `${chars.slice(0, 280).join("")}…` : text;
}

/**
 * ADR0424: prefer the latest nonempty assistant reply; when no assistant reply text exists yet,
 * fall back to the latest nonempty user prompt from the verified transcript.
 */
export function replyPreviewExcerpt(record: ConversationRead, sessionId: string): ReplyPreviewExcerpt {
  if (record.conversation.session_id !== sessionId || !record.history) throw new Error("reply source mismatch");
  const messages = record.history.messages;
  const reply = messages.slice().reverse().find(message => message.role === "assistant" && message.text.trim());
  if (reply) return { role: "assistant", text: truncateExcerpt(reply.text) };
  const prompt = messages.slice().reverse().find(message => message.role === "user" && message.text.trim());
  if (prompt) return { role: "user", text: truncateExcerpt(prompt.text) };
  return null;
}

/** One bounded queue shared by mounted rows; retain excerpts, never full histories. */
export class ReplyPreviews {
  private active = 0;
  private queue: (() => void)[] = [];
  private cache = new Map<string, { excerpt: ReplyPreviewExcerpt; at: number }>();
  read(key: string, sessionId: string, read: () => Promise<ConversationRead>, signal: AbortSignal): Promise<ReplyPreviewExcerpt> {
    return this.readExcerpt(key, () => read().then(record => replyPreviewExcerpt(record, sessionId)), signal);
  }
  /** ADR0494: the mini window's Desktop command already returns the excerpt. */
  readExcerpt(key: string, load: () => Promise<ReplyPreviewExcerpt>, signal: AbortSignal): Promise<ReplyPreviewExcerpt> {
    const cached = this.cache.get(key);
    if (cached && Date.now() - cached.at < 30_000) return Promise.resolve(cached.excerpt);
    return new Promise((resolve, reject) => {
      const abort = () => { this.queue = this.queue.filter(item => item !== run); reject(new Error("cancelled")); };
      const run = () => {
        signal.removeEventListener("abort", abort);
        if (signal.aborted) { reject(new Error("cancelled")); return; }
        this.active += 1;
        void load().then(excerpt => {
          if (signal.aborted) throw new Error("cancelled");
          this.cache.delete(key);
          this.cache.set(key, { excerpt, at: Date.now() });
          while (this.cache.size > 80) this.cache.delete(this.cache.keys().next().value!);
          resolve(excerpt);
        }).catch(reject).finally(() => { this.active -= 1; this.drain(); });
      };
      if (signal.aborted) { reject(new Error("cancelled")); return; }
      signal.addEventListener("abort", abort, { once: true });
      this.queue.push(run);
      this.drain();
    });
  }
  private drain() { while (this.active < 2 && this.queue.length) this.queue.shift()!(); }
}
