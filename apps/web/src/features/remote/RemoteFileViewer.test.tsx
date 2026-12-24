// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { RemoteHttpError, relayMode, remoteRequest } from "./remote";
import { RemoteFileViewer } from "./RemoteFileViewer";

vi.mock("./remote", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./remote")>()),
  remoteRequest: vi.fn(),
  relayMode: vi.fn(() => false),
}));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const request = vi.mocked(remoteRequest);
const relay = vi.mocked(relayMode);
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
  URL.createObjectURL = vi.fn(() => "blob:video");
  URL.revokeObjectURL = vi.fn();
  container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); relay.mockReturnValue(false); });
const open = (candidates: string[]) => act(async () => root.render(<RemoteFileViewer candidates={candidates} onClose={() => undefined} announce={() => undefined} />));
const text = () => document.body.textContent ?? "";
const video = () => document.querySelector("video");

test("ADR0504 asks the Service which candidate exists, then reads that one", async () => {
  request.mockImplementation(async (path: string) => path === "/v1/files/locate"
    ? { path: "/p/projects/x/final/cover.jpg" }
    : { name: "cover.jpg", size: 3, kind: "image", mime: "image/jpeg", data: "AAAA" });
  await open(["/p/final/cover.jpg", "/p/projects/x/final/cover.jpg"]);
  expect(request.mock.calls.map(call => [call[0], call[1]])).toEqual([
    ["/v1/files/locate", { candidates: ["/p/final/cover.jpg", "/p/projects/x/final/cover.jpg"] }],
    ["/v1/files?path=%2Fp%2Fprojects%2Fx%2Ffinal%2Fcover.jpg", undefined],
  ]);
  expect(text()).toContain("/p/projects/x/final/cover.jpg");
  expect(document.querySelector("img")?.getAttribute("src")).toBe("data:image/jpeg;base64,AAAA");
});

test("ADR0504 reports how many places were tried, and an old Service reads the first candidate", async () => {
  request.mockResolvedValueOnce({});
  await open(["/p/a.png", "/p/x/a.png"]);
  expect(text()).toContain("已在 2 个可能位置查找");
  expect(request).toHaveBeenCalledTimes(1);
  await act(async () => root.render(null));
  request.mockReset();
  request.mockRejectedValueOnce(new RemoteHttpError(404)).mockResolvedValueOnce({ name: "a.png", size: 0, kind: "unavailable" });
  await open(["/p/a.png", "/p/y/a.png"]);
  expect(request.mock.calls[1][0]).toBe("/v1/files?path=%2Fp%2Fa.png");
});

test("ADR0504 streams videos directly and assembles relay chunks only after the user asks", async () => {
  request.mockResolvedValue({ name: "v.mp4", size: 5, kind: "video", mime: "video/mp4" });
  await open(["/p/v.mp4"]);
  expect(video()?.getAttribute("src")).toBe("/v1/files/stream?path=%2Fp%2Fv.mp4");
  await act(async () => root.render(null));
  relay.mockReturnValue(true);
  request.mockReset();
  request.mockImplementation(async (path: string) => {
    if (path.startsWith("/v1/files/chunk")) {
      const offset = Number(new URL(path, "http://x").searchParams.get("offset"));
      return { size: 5, offset, data: offset === 0 ? btoa("abc") : btoa("de") };
    }
    return { name: "v.mp4", size: 5, kind: "video", mime: "video/mp4" };
  });
  await open(["/p/v2.mp4"]);
  expect(video()).toBeNull();
  expect(text()).toContain("经 Cloudflare 中继需先完整下载视频（5 B）再播放。");
  expect(request).toHaveBeenCalledTimes(1);
  await act(async () => { [...document.querySelectorAll("button")].find(item => item.textContent === "加载并播放")!.click(); });
  expect(request.mock.calls.slice(1).map(call => call[0])).toEqual([
    "/v1/files/chunk?path=%2Fp%2Fv2.mp4&offset=0",
    "/v1/files/chunk?path=%2Fp%2Fv2.mp4&offset=3",
  ]);
  const blob = vi.mocked(URL.createObjectURL).mock.calls[0][0] as Blob;
  expect([blob.type, blob.size]).toEqual(["video/mp4", 5]);
  expect(video()?.getAttribute("src")).toBe("blob:video");
  await act(async () => root.render(null));
  expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:video");
});

test("ADR0504 stops a relay video that changes while loading", async () => {
  relay.mockReturnValue(true);
  request.mockImplementation(async (path: string) => path.startsWith("/v1/files/chunk")
    ? { size: 9, offset: 0, data: btoa("abc") }
    : { name: "v.mp4", size: 5, kind: "video", mime: "video/mp4" });
  await open(["/p/v.mp4"]);
  await act(async () => { [...document.querySelectorAll("button")].find(item => item.textContent === "加载并播放")!.click(); });
  expect(text()).toContain("视频在读取过程中发生变化，请重试。");
  expect(URL.createObjectURL).not.toHaveBeenCalled();
});
