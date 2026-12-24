import type { RemoteSessionHistory, SendStatus } from "./remote";
import type { ImageRef } from "./remoteImages";

type Messages = RemoteSessionHistory["messages"];
export type RemoteSend = {
  images?: ImageRef[];
  id: string;
  text: string;
  phase: "sending" | "confirmed" | "failed";
  boundary: string[];
  matchedId?: string;
  answered?: boolean;
  restoredRevision?: number;
  resultState?: SendStatus["state"];
  checking?: boolean;
  queryError?: string;
  error?: string;
};
export type ComposerState = { draft: string; draftRevision?: number; images?: ImageRef[]; sends: RemoteSend[] };

export function beginSend(state: ComposerState, id: string, messages: Messages): ComposerState {
  return { draft: "", images: [], sends: [...state.sends, { id, text: state.draft, images:state.images, phase: "sending", boundary: messages.slice(-128).map((message) => message.id) }] };
}

export function finishSend(state: ComposerState, id: string, confirmed: boolean): ComposerState {
  const send = state.sends.find((item) => item.id === id);
  if (!send) return state;
  const restore = !confirmed && !state.draft && !state.images?.length;
  const draftRevision = (state.draftRevision ?? 0) + (restore ? 1 : 0);
  return {
    draftRevision,
    images: restore ? send.images : state.images,
    draft: restore ? send.text : state.draft,
    sends: state.sends.map((item): RemoteSend => item.id === id ? { ...item, phase: confirmed ? "confirmed" : "failed", restoredRevision: restore ? draftRevision : item.restoredRevision } : item)
      .filter((item) => !(item.phase === "confirmed" && item.matchedId && item.answered)),
  };
}

const visibleText = (text: string) => text.replace(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/g, "").trim();

/** Display reconciliation only: delivery is confirmed by the Service acknowledgement or receipt. */
export function reconcileSends(sends: RemoteSend[], messages: Messages): RemoteSend[] {
  const used = new Set(sends.flatMap((item) => item.matchedId ? [item.matchedId] : []));
  return sends.map((send) => {
    if (send.phase === "failed") return send;
    let matched = send.matchedId ? messages.findIndex((message) => message.id === send.matchedId) : -1;
    if (!send.matchedId) {
      const boundary = new Set(send.boundary);
      const lastAnchor = messages.reduce((last, message, index) => boundary.has(message.id) ? index : last, -1);
      // If a nonempty baseline has entirely fallen out of the window, correspondence is unknown.
      if (send.boundary.length && lastAnchor < 0) return send;
      matched = messages.findIndex((message, index) => index > lastAnchor && !used.has(message.id) && message.role === "user" && visibleText(message.text) === (visibleText(send.text) || (send.images?.length ? "[图片]" : "")));
    }
    if (matched < 0) return send;
    const matchedId = messages[matched].id;
    used.add(matchedId);
    return { ...send, matchedId, answered: send.answered || messages.slice(matched + 1).some((message) => message.role === "assistant") };
  }).filter((send) => !(send.phase === "confirmed" && send.matchedId && send.answered));
}

/** A receipt GET can recover a lost acknowledgement, but never invokes the send endpoint. */
export function applySendStatus(state: ComposerState, result: SendStatus): ComposerState {
  const send = state.sends.find((item) => item.id === result.operation_id);
  if (!send) return state;
  if (result.state === "succeeded") {
    if (!result.native_action_id) throw new Error("Invalid send receipt");
    const clearRestored = send.restoredRevision !== undefined && send.restoredRevision === state.draftRevision;
    return finishSend({ ...state, draft: clearRestored ? "" : state.draft, images:clearRestored?[]:state.images }, send.id, true);
  }
  return { ...state, sends: state.sends.map((item) => item.id === send.id ? { ...item, resultState: result.state, checking: false, queryError: undefined } : item) };
}
