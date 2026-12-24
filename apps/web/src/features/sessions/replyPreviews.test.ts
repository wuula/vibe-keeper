import { expect, it, vi } from "vitest";
import type { ConversationRead } from "../../lib/model";
import { replyPreviewExcerpt, ReplyPreviews } from "./replyPreviews";

const record = (id = "s"): ConversationRead => ({ conversation: { session_id: id, status: "idle", actions: { send: false, stop: false, fork: false, guard: false } }, history: { truncated: false, messages: [{ id: "1", role: "assistant", text: "first" }, { id: "2", role: "assistant", text: "latest\nreply" }, { id: "3", role: "user", text: "private prompt" }] } });
it("prefers the latest nonempty assistant text, falls back to the latest user prompt before any reply, and checks identity", () => {
  expect(replyPreviewExcerpt(record(), "s")).toEqual({ role: "assistant", text: "latest reply" });
  expect(() => replyPreviewExcerpt(record("other"), "s")).toThrow();
  const value = record();
  value.history!.messages = [{ id: "1", role: "user", text: "first\nprompt" }, { id: "2", role: "user", text: "latest\nprompt" }, { id: "3", role: "assistant", text: "   \n " }];
  expect(replyPreviewExcerpt(value, "s")).toEqual({ role: "user", text: "latest prompt" });
  value.history!.messages = [{ id: "1", role: "user", text: "😀".repeat(300) }];
  const longPrompt = replyPreviewExcerpt(value, "s");
  expect(longPrompt?.role).toBe("user");
  expect(Array.from(longPrompt!.text)).toHaveLength(281);
  value.history!.messages = [];
  expect(replyPreviewExcerpt(value, "s")).toBeNull();
  value.history!.messages.push({ id: "2", role: "assistant", text: "😀".repeat(300) });
  const longReply = replyPreviewExcerpt(value, "s");
  expect(longReply?.role).toBe("assistant");
  expect(Array.from(longReply!.text)).toHaveLength(281);
});
it("bounds parallel reads, cancels queued requests and never caches a late cancelled result", async () => {
  const previews = new ReplyPreviews();
  let release!: (value: ConversationRead) => void;
  const slow = new Promise<ConversationRead>(resolve => { release = resolve; });
  const read = vi.fn(() => slow);
  const controllers = Array.from({ length: 4 }, () => new AbortController());
  const requests = controllers.map((controller, index) => previews.read(String(index), "s", read, controller.signal).catch(() => "cancelled"));
  expect(read).toHaveBeenCalledTimes(2);
  controllers[0].abort(); controllers[2].abort();
  release(record());
  expect(await Promise.all(requests)).toEqual(["cancelled", { role: "assistant", text: "latest reply" }, "cancelled", { role: "assistant", text: "latest reply" }]);
  expect(read).toHaveBeenCalledTimes(3);
  await previews.read("0", "s", read, new AbortController().signal);
  expect(read).toHaveBeenCalledTimes(4);
});
it("expires and evicts the bounded excerpt cache", async () => {
  const previews = new ReplyPreviews(); const read = vi.fn(async () => record());
  const now = vi.spyOn(Date, "now").mockReturnValue(1000);
  try {
    await previews.read("s", "s", read, new AbortController().signal);
    await previews.read("s", "s", read, new AbortController().signal);
    expect(read).toHaveBeenCalledTimes(1);
    now.mockReturnValue(31_001);
    await previews.read("s", "s", read, new AbortController().signal);
    expect(read).toHaveBeenCalledTimes(2);
    for (let i = 0; i < 80; i++) await previews.read(String(i), "s", read, new AbortController().signal);
    await previews.read("s", "s", read, new AbortController().signal);
    expect(read).toHaveBeenCalledTimes(83);
  } finally { now.mockRestore(); }
});
