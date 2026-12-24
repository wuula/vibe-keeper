import type { ConversationRead } from "./model";

type History = NonNullable<ConversationRead["history"]>;
type Diagnostic = NonNullable<History["diagnostics"]>[number];

/** Use native record placement before grouping; timestamps and text never establish identity. */
export function placeConversationDiagnostics(messages: History["messages"], diagnostics: Diagnostic[]) {
  const ids = new Set(messages.map(message => message.id));
  const lastByTurn = new Map<string, string>();
  for (const message of messages) {
    if (message.native_turn_id) lastByTurn.set(message.native_turn_id, message.id);
  }
  const after = new Map<string, Diagnostic[]>();
  const tail: Diagnostic[] = [];
  for (const diagnostic of diagnostics) {
    const anchor = diagnostic.after_message_id && ids.has(diagnostic.after_message_id)
      ? diagnostic.after_message_id : diagnostic.native_turn_id ? lastByTurn.get(diagnostic.native_turn_id) : undefined;
    if (anchor) {
      const bucket = after.get(anchor) ?? [];
      bucket.push(diagnostic);
      after.set(anchor, bucket);
    } else tail.push(diagnostic);
  }
  return { after, tail };
}
