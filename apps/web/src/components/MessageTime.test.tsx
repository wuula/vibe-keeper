import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { MessageTime, nativeMessageDate } from "./MessageTime";
import { remoteReplyGroups } from "../features/remote/remoteReplyGroups";
import { groupConversationMessages } from "../features/sessions/SessionsPage";
import type { RemoteSessionHistory } from "../features/remote/remote";

test("native times preserve offsets and reject missing, ambiguous or invalid calendar dates", () => {
  expect(nativeMessageDate("2026-10-06T00:01:02.345+08:00")?.toISOString()).toBe("2026-10-05T16:01:02.345Z");
  expect(nativeMessageDate("2024-02-29T23:59:59-05:00")?.toISOString()).toBe("2024-03-01T04:59:59.000Z");
  for (const invalid of [undefined, "", "invalid", "2026-10-06", "2026-10-06T12:00:00", "2026-02-29T12:00:00Z", "2026-02-30T12:00:00Z", "2026-13-01T12:00:00Z", "2026-00-01T12:00:00Z", "2026-01-00T12:00:00Z", "2026-01-01T24:00:00Z", "2026-01-01T12:00:00+24:00"]) {
    expect(nativeMessageDate(invalid)).toBeNull();
    const html = renderToStaticMarkup(<MessageTime recordedAt={invalid} />);
    expect(html).toContain("完成时间未知");
    expect(html).not.toContain("<time");
  }
  expect(renderToStaticMarkup(<MessageTime recordedAt="2026-10-06T00:01:02Z" ongoing />)).toContain("更新于");
  expect(renderToStaticMarkup(<MessageTime pending />)).toContain("完成时间待确认");
});

test("both clients keep the last message time through grouping, append, refresh and missing tail", () => {
  const messages: RemoteSessionHistory["messages"] = [
    { id: "u1", role: "user" as const, text: "question", recorded_at: "2026-10-05T23:59:59Z" },
    { id: "a1", role: "assistant" as const, text: "progress", recorded_at: "2026-10-06T00:00:01Z" },
    { id: "a2", role: "assistant" as const, text: "answer", recorded_at: "2026-10-06T00:00:03Z" },
  ];
  for (const group of [groupConversationMessages, (items: typeof messages) => remoteReplyGroups(items, false)]) {
    expect(group(messages.slice(0, 2)).at(-1)?.recordedAt).toBe(messages[1].recorded_at);
    const complete = group(messages);
    expect(complete).toHaveLength(2);
    expect(complete[0].recordedAt).toBe(messages[0].recorded_at);
    expect(complete[1]).toMatchObject({ text: "progress\n\nanswer", recordedAt: messages[2].recorded_at });
    expect(group(structuredClone(messages))).toEqual(complete);
    const unknown = { id: "a3", role: "assistant" as const, text: "unknown time" };
    expect(group([...messages, unknown]).at(-1)?.recordedAt).toBeUndefined();
  }
});
