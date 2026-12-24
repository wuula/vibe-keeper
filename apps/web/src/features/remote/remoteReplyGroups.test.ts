import { expect, test } from "vitest";
import { remoteReplyGroups } from "./remoteReplyGroups";

for (const turn of ["turn-a", undefined]) {
  test(`reuses the question's reply frame through partial output and completion (${turn ?? "Claude"})`, () => {
    const user = { id: "u1", role: "user" as const, text: "提问", native_turn_id: turn };
    const first = { id: "a1", role: "assistant" as const, text: "第一段", native_turn_id: turn };
    const second = { ...first, id: "a2", text: "第二段" };
    const placeholder = remoteReplyGroups([user], true, turn).at(-1)!;
    const partial = remoteReplyGroups([user, first], true, turn).at(-1)!;
    const complete = remoteReplyGroups([user, first, second], false, turn);
    expect(partial).toMatchObject({ id: placeholder.id, text: "第一段", replying: true });
    expect(complete).toHaveLength(2);
    expect(complete[1]).toMatchObject({ id: placeholder.id, text: "第一段\n\n第二段" });
    expect(complete[1].replying).toBeUndefined();
  });
}

test("a pending send has its own reply while distinct native turns keep separate text", () => {
  const old = { id: "old", role: "assistant" as const, text: "旧回答", native_turn_id: "old-turn" };
  for (const pending of ["new-send"]) {
    const groups = remoteReplyGroups([old], true, "new-turn", pending);
    expect(groups).toHaveLength(2);
    expect(groups[0].replying).toBeUndefined();
    expect(groups[1]).toMatchObject({ text: "", replying: true });
    expect(groups[1].id).not.toBe(groups[0].id);
  }
  const messages = [old, { ...old, id: "new", text: "新回答", native_turn_id: "new-turn" }];
  const groups = remoteReplyGroups(messages, true, "new-turn");
  expect(groups).toHaveLength(2);
  expect(groups[1]).toMatchObject({ text: "新回答", replying: true });
  expect(remoteReplyGroups(messages.slice(1), true, "new-turn")[0].id).toBe(groups[1].id);
});

test("adjacent user messages from distinct native turns keep separate bubbles", () => {
  const groups = remoteReplyGroups([
    { id: "u1", role: "user", text: "第一轮", native_turn_id: "turn-a" },
    { id: "u2", role: "user", text: "第二轮", native_turn_id: "turn-b" },
  ], false);
  expect(groups.map((group) => group.text)).toEqual(["第一轮", "第二轮"]);
  expect(remoteReplyGroups([
    { id: "u1", role: "user", text: "旧记录" },
    { id: "u2", role: "user", text: "带回合记录", native_turn_id: "turn-a" },
  ], false)).toHaveLength(1);
});

test("an answer updated in place has no duplicated text and unknown state has no placeholder", () => {
  const message = { id: "a1", role: "assistant" as const, text: "partial" };
  const before = remoteReplyGroups([message], true, "turn");
  const after = remoteReplyGroups([{ ...message, text: "partial and more" }], true, "turn");
  expect(after).toHaveLength(1);
  expect(after[0]).toMatchObject({ id: before[0].id, text: "partial and more" });
  expect(remoteReplyGroups([], false)).toEqual([]);
});

test("a follow-up question within the same native turn has its own stable reply key", () => {
  const messages = [
    { id: "u1", role: "user" as const, text: "first", native_turn_id: "same-turn" },
    { id: "a1", role: "assistant" as const, text: "answer", native_turn_id: "same-turn" },
    { id: "u2", role: "user" as const, text: "follow-up", native_turn_id: "same-turn" },
  ];
  const pending = remoteReplyGroups(messages, true, "same-turn");
  const next = remoteReplyGroups([...messages, { ...messages[1], id: "a2" }], true, "same-turn");
  expect(new Set(next.map(group => group.id)).size).toBe(next.length);
  expect(next.at(-1)?.id).toBe(pending.at(-1)?.id);
  expect(next[1].replying).toBeUndefined();
});

for (const turn of ["history-turn", undefined]) {
  test(`turn status ahead of history attaches dots to the existing tail (${turn ?? "Claude"})`, () => {
    const messages = [
      { id: "u1", role: "user" as const, text: "问题", native_turn_id: turn },
      { id: "a1", role: "assistant" as const, text: "已经收到的正文", native_turn_id: turn },
    ];
    const before = remoteReplyGroups(messages, true, turn);
    const ahead = remoteReplyGroups(messages, true, "next-native-turn");
    expect(ahead).toHaveLength(2);
    expect(ahead[1]).toMatchObject({ id: before[1].id, text: "已经收到的正文", turn, replying: true });
    expect(ahead.some(group => group.text === "")).toBe(false);
    expect(remoteReplyGroups(messages, false, "next-native-turn")[1].replying).toBeUndefined();
    const question = { id: "u2", role: "user" as const, text: "新问题", native_turn_id: "next-native-turn" };
    const asked = remoteReplyGroups([...messages, question], true, "next-native-turn");
    expect(asked[1].replying).toBeUndefined();
    expect(asked.at(-1)).toMatchObject({ text: "", replying: true });
  });
}


test("errors separate repeated questions and partial answers without duplicate reply keys", () => {
  const messages = [
    { id: "u1", role: "user" as const, text: "hi" },
    { id: "u2", role: "user" as const, text: "hi" },
    { id: "a1", role: "assistant" as const, text: "partial" },
    { id: "a2", role: "assistant" as const, text: "recovered" },
  ];
  const breaks = new Set(["u1", "u2", "a1"]);
  const groups = remoteReplyGroups(messages, true, undefined, undefined, breaks);
  expect(groups.map(group => group.text)).toEqual(["hi", "hi", "partial", "recovered"]);
  expect(groups.map(group => group.lastMessageId)).toEqual(["u1", "u2", "a1", "a2"]);
  expect(new Set(groups.map(group => group.id)).size).toBe(groups.length);
  expect(groups.at(-1)?.replying).toBe(true);
  expect(remoteReplyGroups(messages, false, undefined, undefined, breaks).at(-1)?.id).toBe(groups.at(-1)?.id);
});
