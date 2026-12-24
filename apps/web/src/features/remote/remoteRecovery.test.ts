import { describe, expect, it } from "vitest";
import { RemoteRecoveryStore, validRecoveryScope } from "./remoteRecovery";
import { applySendStatus, beginSend } from "./remoteConversationState";

const id = "codex:012345abcdef:00000000-0000-4000-8000-000000000001";
function storage() {
  const values = new Map<string, string>();
  return { values, getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { values.set(key, value); }, removeItem: (key: string) => { values.delete(key); } };
}
describe("browser recovery", () => {
  it("isolates devices and sessions, preserves active selection and clears logout data", () => {
    const disk = storage(); const a = new RemoteRecoveryStore("device-a", disk); const b = new RemoteRecoveryStore("device-b", disk);
    a.save(id, { draft: "待续", sends: [] }, true);
    expect(a.active()).toBe(id); expect(a.load(id)?.draft).toBe("待续"); expect(b.load(id)).toBeUndefined(); expect(a.load(id + "2")).toBeUndefined();
    a.select(null); expect(a.active()).toBeUndefined(); a.clear(); expect(a.load(id)).toBeUndefined();
  });
  it("restores an interrupted submission with its original ID and only settles the matching revision", () => {
    const disk = storage(); const store = new RemoteRecoveryStore("device", disk);
    store.save(id, beginSend({ draft: "原消息", sends: [] }, "operation-1", []));
    const state = new RemoteRecoveryStore("device", disk).load(id)!;
    expect(state).toMatchObject({ draft: "原消息", sends: [{ id: "operation-1", phase: "failed" }] });
    expect(applySendStatus(state, { operation_id: "operation-1", state: "not_found" }).draft).toBe("原消息");
    expect(applySendStatus(state, { operation_id: "operation-1", state: "succeeded", native_action_id: "native" }).draft).toBe("");
    expect(applySendStatus({ ...state, draft: "新草稿", draftRevision: state.draftRevision! + 1 }, { operation_id: "operation-1", state: "succeeded", native_action_id: "native" }).draft).toBe("新草稿");
  });
  it("repairs malformed records and exposes quota failures instead of claiming persistence", () => {
    const disk = storage(); const store = new RemoteRecoveryStore("device", disk);
    disk.values.set("vibe-remote-recovery-v1:device", "bad-json"); expect(store.load(id)).toBeUndefined();
    store.save(id, { draft: "repaired", sends: [] }); expect(store.load(id)?.draft).toBe("repaired");
    disk.setItem = () => { throw new Error("quota"); }; expect(() => store.save(id, { draft: "new", sends: [] })).toThrow("quota");
    expect(validRecoveryScope("untrusted scope")).toBeNull(); expect(validRecoveryScope("00000000-0000-4000-8000-000000000001")).not.toBeNull();
  });
  it("expires old data and bounds storage without copying conversation history", () => {
    const disk = storage(); const store = new RemoteRecoveryStore("device", disk);
    for (let i = 0; i < 30; i++) store.save(id + i, { draft: String(i), sends: [] });
    const saved = JSON.parse([...disk.values.values()][0]); expect(Object.keys(saved.sessions)).toHaveLength(24);
    for (const row of Object.values(saved.sessions) as { at: number }[]) row.at = 0;
    disk.values.set("vibe-remote-recovery-v1:device", JSON.stringify(saved)); expect(store.load(id + "29")).toBeUndefined();
  });
});

it("persists only validated image references and recovers interrupted image-only sends", () => {
  const disk=storage(), store=new RemoteRecoveryStore("device",disk);
  const image={id:"00000000-0000-4000-8000-000000000003",name:"a.png",size:68,mime:"image/png"};
  store.save(id,beginSend({draft:"",images:[image],sends:[]},"op",[]));
  expect(store.load(id)).toMatchObject({images:[image],sends:[{images:[image],phase:"failed"}]});
  expect([...disk.values.values()][0]).not.toContain("base64");
  store.save(id,{draft:"",sends:[],images:[{...image,mime:"image/svg+xml"}]});
  expect(store.load(id)).toBeUndefined();
});
