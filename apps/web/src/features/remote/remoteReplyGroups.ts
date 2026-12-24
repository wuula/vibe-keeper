import type { RemoteSessionHistory } from "./remote";

type Message = RemoteSessionHistory["messages"][number];
export type ReplyGroup = { id: string; role: Message["role"]; text: string; turn?: string; replying?: boolean; recordedAt?: string; lastMessageId?: string };
const replyKey = (turn?: string, question?: string) => `reply:${turn ?? ""}:${question ?? (turn ? "" : "unanchored")}`;

/** Display keys are not native identities. Native turns and diagnostic positions define grouping boundaries. */
export function remoteReplyGroups(messages: Message[], replying: boolean, currentTurn?: string, pendingId?: string, breakAfter: ReadonlySet<string> = new Set()): ReplyGroup[] {
  const groups: ReplyGroup[] = [];
  let question: ReplyGroup | undefined;
  let answerBoundary: string | undefined;
  for (const [index, message] of messages.entries()) {
    const previous = groups.at(-1);
    if (previous?.role === "assistant" && message.role === "assistant" && previous.lastMessageId && breakAfter.has(previous.lastMessageId)) answerBoundary = message.id;
    const sameTurn = !previous?.turn || !message.native_turn_id || previous.turn === message.native_turn_id;
    if (previous?.role === message.role && sameTurn && !(previous.lastMessageId && breakAfter.has(previous.lastMessageId))) {
      previous.text += `\n\n${message.text}`;
      previous.turn ??= message.native_turn_id;
      previous.recordedAt = message.recorded_at;
    } else {
      // Claude has no per-message turn ID: use the preceding question as the reply boundary.
      const turn = message.native_turn_id ?? (message.role === "assistant" ? question?.turn : undefined);
      const tailTurn = !pendingId && !messages.slice(index + 1).some(item => item.role === "user") ? currentTurn : undefined;
      groups.push({ id: message.role === "user" ? message.id : replyKey(turn ?? (question ? undefined : tailTurn), answerBoundary ?? question?.id),
        role: message.role, text: message.text, turn, recordedAt: message.recorded_at });
    }
    groups.at(-1)!.lastMessageId = message.id;
    if (message.role === "user") { question = groups.at(-1); answerBoundary = undefined; }
  }
  if (replying) {
    const last = groups.at(-1);
    // The indicator describes ongoing session work. A newer status turn can arrive before
    // history; keep it on the visible answer instead of creating an empty second bubble.
    // Native turn IDs still separate the actual message groups above.
    if (!pendingId && last?.role === "assistant") {
      last.replying = true;
    } else {
      groups.push({ id: pendingId ? `pending-reply:${pendingId}` : replyKey(last?.role === "user" ? last.turn : currentTurn, question?.id),
        role: "assistant", text: "", replying: true });
    }
  }
  return groups;
}
