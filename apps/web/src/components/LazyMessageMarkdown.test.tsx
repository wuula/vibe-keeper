// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it } from "vitest";
import { LazyMessageMarkdown, prefetchMessageMarkdown } from "./LazyMessageMarkdown";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("lazy message Markdown (ADR0521)", () => {
  it("shows escaped plain text first, then the same Markdown rendering and safety", async () => {
    const host = document.createElement("div");
    const root = createRoot(host);
    const text = "- 第一项\n\n<script>alert(1)</script>";
    await act(async () => root.render(<LazyMessageMarkdown text={text} announce={() => undefined} />));
    const pending = host.querySelector(".message-markdown .markdown-pending");
    if (pending) expect(pending.textContent).toBe(text);
    prefetchMessageMarkdown();
    await act(async () => { await import("./MessageMarkdown"); });
    await waitUntil(() => host.querySelector(".message-markdown li") !== null);
    expect(host.querySelector(".message-markdown li")?.textContent).toBe("第一项");
    expect(host.querySelector("script")).toBeNull();
    expect(host.querySelector(".markdown-pending")).toBeNull();
    act(() => root.unmount());
  });
});

async function waitUntil(condition: () => boolean) {
  for (let attempt = 0; attempt < 50 && !condition(); attempt++) {
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)); });
  }
}
