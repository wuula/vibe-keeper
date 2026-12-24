import { expect, it } from "vitest";
import { mergeHistory, mergeLatestRead } from "./remoteHistory";
import type { RemoteSessionRead } from "./remote";
const message = (id:string,text=id) => ({id,role:"user" as const,text});
it("merges overlapping pages by native identity, retaining repeated text and refreshed messages",()=>{
  const merged=mergeHistory({messages:[message("a","same"),message("b","same")],truncated:true},{messages:[message("b","updated"),message("c","same")],truncated:false});
  expect(merged.messages.map(m=>m.id)).toEqual(["a","b","c"]);expect(merged.messages[1].text).toBe("updated");
});
it("keeps loaded older pages on overlapping refresh, but rejects cross-session and disconnected snapshots",()=>{
  const previous={conversation:{session_id:"one"},history:{messages:[message("a"),message("b")],truncated:true},next_cursor:"before-a"} as RemoteSessionRead;
  const latest={conversation:{session_id:"one"},history:{messages:[message("b"),message("c")],truncated:true},next_cursor:"before-b"} as RemoteSessionRead;
  expect(mergeLatestRead(previous,latest,true).history?.messages.map(m=>m.id)).toEqual(["a","b","c"]);
  expect(mergeLatestRead(previous,latest,true).next_cursor).toBe("before-a");
  expect(mergeLatestRead(previous,{...latest,conversation:{...latest.conversation,session_id:"two"}},true).history).toBe(latest.history);
  expect(mergeLatestRead(previous,{...latest,history:{messages:[message("new")],truncated:false}},true).history?.messages).toEqual([message("new")]);
});
