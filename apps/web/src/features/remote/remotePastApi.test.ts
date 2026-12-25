import { expect, test } from "vitest";
import { appendPastSessions, pastSessionError, pastSessionsUri, resumeConfigText, resumeRefused, type PastSession } from "./remotePastApi";
import { RemoteHttpError, RemoteTimeoutError } from "./remote";

const row = (id: string, extra: Partial<PastSession> = {}): PastSession => ({ session_id: id, tool: "codex", title: id, working_directory: "/work", updated_at_ms: 1, ...extra });

test("queries leave out empty filters and encode the rest", () => {
  expect(pastSessionsUri({ q: "", before: undefined })).toBe("/v1/past-sessions");
  expect(pastSessionsUri({ q: "登录 a&b", directory: "/work/a b" })).toBe("/v1/past-sessions?q=%E7%99%BB%E5%BD%95+a%26b&directory=%2Fwork%2Fa+b");
});

test("an older page never repeats a conversation", () => {
  expect(appendPastSessions([row("a"), row("b")], [row("b"), row("c")]).map((item) => item.session_id)).toEqual(["a", "b", "c"]);
});

test("errors separate an old computer version from a missing conversation", () => {
  expect(pastSessionError(new RemoteHttpError(404))).toContain("版本较旧");
  expect(pastSessionError(new RemoteHttpError(404, "conversation_not_found"))).toContain("已找不到");
});

test("only definite refusals allow a new attempt", () => {
  expect([409, 404, 501, 401].map((status) => resumeRefused(new RemoteHttpError(status)))).toEqual([true, true, true, true]);
  expect([500, 502, 503].map((status) => resumeRefused(new RemoteHttpError(status)))).toEqual([false, false, false]);
  expect(resumeRefused(new RemoteTimeoutError(true))).toBe(false);
});

test("the configuration used to continue is explained", () => {
  expect(resumeConfigText(row("a", { launch_config: { source: "saved", config_id: "c", revision: 1, name: "工作" } }))).toContain("“工作”");
  expect(resumeConfigText(row("a", { tool: "pi", launch_config: { source: "local_default" } }))).toContain("电脑默认配置");
});
