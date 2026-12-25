import { expect, test } from "vitest";
import { branchableReplies, branchRefusal } from "./RemoteBranch";
import { remoteReplyGroups } from "./remoteReplyGroups";
import { RemoteHttpError, RemoteTimeoutError } from "./remote";

const message = (id: string, role: "user" | "assistant") => ({ id, role, text: id });
const history = [message("q1", "user"), message("a1", "assistant"), message("a1-more", "assistant"), message("q2", "user"), message("a2", "assistant")];

test("only finished replies can be branched, at the last message of the bubble", () => {
  const groups = remoteReplyGroups(history, false);
  const chosen = (running: boolean, list = groups) => { const ids = branchableReplies(list, running); return list.filter((group) => ids.has(group.id)).map((group) => group.lastMessageId); };
  expect(chosen(false)).toEqual(["a1-more", "a2"]);
  expect(chosen(true)).toEqual(["a1-more"]);
  expect(chosen(false, remoteReplyGroups(history, true))).toEqual(["a1-more"]);
});

test("a refusal is explained and an unknown result never counts as one", () => {
  expect(branchRefusal(new RemoteHttpError(409), "claude")).toContain("还没有完成");
  expect(branchRefusal(new RemoteHttpError(501), "antigravity")).toContain("Antigravity");
  expect(branchRefusal(new RemoteHttpError(404), "pi")).toContain("版本较旧");
  expect(branchRefusal(new RemoteHttpError(404, "conversation_not_found"), "pi")).toContain("找不到");
  expect(branchRefusal(new RemoteHttpError(503), "codex")).toBeUndefined();
  expect(branchRefusal(new RemoteTimeoutError(true), "codex")).toBeUndefined();
});
