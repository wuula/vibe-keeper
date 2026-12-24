import { expect, test } from "vitest";
import { placeConversationDiagnostics } from "./conversationDiagnostics";

const messages = [
  { id: "u1", role: "user" as const, text: "hi", native_turn_id: "same-turn", recorded_at: "2026-10-18T12:00:02Z" },
  { id: "u2", role: "user" as const, text: "hi", native_turn_id: "same-turn", recorded_at: "2026-10-18T12:00:01Z" },
];

test("native message position wins over shared turn, identical text and backwards time", () => {
  const first = { id: "e1", kind: "error" as const, text: "same error", native_turn_id: "same-turn", after_message_id: "u1", recorded_at: "invalid" };
  const retry = { ...first, id: "retry" };
  const second = { ...first, id: "e2", after_message_id: "u2" };
  const placed = placeConversationDiagnostics(messages, [first, retry, second]);
  expect(placed.after.get("u1")).toEqual([first, retry]);
  expect(placed.after.get("u2")).toEqual([second]);
  expect(placed.tail).toEqual([]);
});

test("old or trimmed anchors fall back to a proven turn or the history tail", () => {
  const turn = { id: "turn", kind: "error" as const, text: "turn error", native_turn_id: "same-turn" };
  const trimmed = { id: "trimmed", kind: "error" as const, text: "hi", after_message_id: "trimmed-message" };
  const legacy = { id: "legacy", kind: "error" as const, text: "legacy error" };
  const placed = placeConversationDiagnostics(messages, [turn, trimmed, legacy]);
  expect(placed.after.get("u2")).toEqual([turn]);
  expect(placed.tail).toEqual([trimmed, legacy]);
  expect(placeConversationDiagnostics([], [trimmed, legacy]).tail).toEqual([trimmed, legacy]);
});
