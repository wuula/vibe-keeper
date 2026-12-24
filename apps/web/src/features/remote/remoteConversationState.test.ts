import { describe, expect, it } from "vitest";
import { applySendStatus, beginSend, finishSend, reconcileSends } from "./remoteConversationState";
import type { RemoteSessionHistory } from "./remote";

const history: RemoteSessionHistory["messages"] = [{ id: "old-u", role: "user", text: "继续" }, { id: "old-a", role: "assistant", text: "旧回答" }];
describe("remote message reconciliation", () => {
  it("does not match old repeated text or an old answer", () => {
    const state = finishSend(beginSend({ draft: "继续", sends: [] }, "op1", history), "op1", true);
    expect(reconcileSends(state.sends, history)[0]).toMatchObject({ phase: "confirmed" });
    expect(reconcileSends(state.sends, history)[0].matchedId).toBeUndefined();
    const next = [...history, { id: "new-u", role: "user" as const, text: "继续" }];
    expect(reconcileSends(state.sends, next)[0]).toMatchObject({ matchedId: "new-u", answered: false });
    expect(reconcileSends(state.sends, [...next, { id: "new-a", role: "assistant", text: "新回答" }])).toEqual([]);
  });
  it("preserves new edits after failure and restores only an empty draft", () => {
    const state = beginSend({ draft: "原文", sends: [] }, "op1", history);
    expect(finishSend({ ...state, draft: "新草稿" }, "op1", false).draft).toBe("新草稿");
    expect(finishSend(state, "op1", false).draft).toBe("原文");
  });
  it("matches repeated sends one-to-one, even when records precede acknowledgements", () => {
    const first = beginSend({ draft: "继续", sends: [] }, "op1", history);
    const second = beginSend({ ...first, draft: "继续" }, "op2", history);
    const messages = [...history, { id: "u1", role: "user" as const, text: "继续" }];
    const sends = reconcileSends(second.sends, messages);
    expect(sends[0].matchedId).toBe("u1");
    expect(sends[1].matchedId).toBeUndefined();
    expect(finishSend({ draft: "", sends }, "op1", true).sends[0].phase).toBe("confirmed");
  });
  it("keeps unproven echoes when the entire baseline disappears", () => {
    const state = beginSend({ draft: "继续", sends: [] }, "op1", history);
    expect(reconcileSends(state.sends, [{ id: "other", role: "user", text: "继续" }])[0].matchedId).toBeUndefined();
  });
});

describe("read-only send lookup", () => {
  it("recovers a lost ACK without discarding edits, even identical new text", () => {
    const failed = finishSend(beginSend({ draft: "继续", sends: [] }, "op1", history), "op1", false);
    const receipt = { operation_id: "op1", state: "succeeded" as const, native_action_id: "native-1" };
    expect(applySendStatus(failed, receipt)).toMatchObject({ draft: "", sends: [{ phase: "confirmed" }] });
    expect(applySendStatus({ ...failed, draftRevision: (failed.draftRevision ?? 0) + 1 }, receipt).draft).toBe("继续");
    expect(applySendStatus(failed, { operation_id: "op1", state: "not_found" }).sends[0].phase).toBe("failed");
    expect(() => applySendStatus(failed, { operation_id: "op1", state: "succeeded" })).toThrow();
  });
});

it("image recovery never mixes an old message into new attachments or clears a later edit", () => {
  const image = { id: "00000000-0000-4000-8000-000000000001", name: "a.png", size: 68, mime: "image/png" };
  const sending = beginSend({ draft: "", images:[image], sends:[] }, "op", []);
  const failed = finishSend(sending, "op", false);
  expect(failed.images).toEqual([image]);
  const next = {...failed,draftRevision:failed.draftRevision!+1};
  expect(applySendStatus(next,{operation_id:"op",state:"succeeded",native_action_id:"turn"}).images).toEqual([image]);
  expect(applySendStatus(failed,{operation_id:"op",state:"succeeded",native_action_id:"turn"}).images).toEqual([]);
  expect(finishSend({...sending,images:[image]},"op",false).draft).toBe("");
  const confirmed=finishSend(sending,"op",true);
  expect(reconcileSends(confirmed.sends,[{id:"image-message",role:"user",text:"[图片]"}])[0].matchedId).toBe("image-message");
  const whitespace=beginSend({draft:" \n",images:[image],sends:[]},"op2",[]);
  expect(reconcileSends(whitespace.sends,[{id:"image-message",role:"user",text:"[图片]"}])[0].matchedId).toBe("image-message");
});
