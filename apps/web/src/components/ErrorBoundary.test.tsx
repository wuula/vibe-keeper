// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AppErrorBoundary, formatErrorReport } from "./ErrorBoundary";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Boom({ message }: { message: string }): never {
  throw new Error(message);
}

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

describe("AppErrorBoundary (ADR0558)", () => {
  it("renders children untouched when no render error occurs", () => {
    act(() => {
      root.render(<AppErrorBoundary><div>正常内容</div></AppErrorBoundary>);
    });
    expect(host.textContent).toContain("正常内容");
  });

  it("catches render errors, strips URL secrets, and supports copy and reload", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    const onReload = vi.fn();

    act(() => {
      root.render(
        <AppErrorBoundary onReload={onReload}>
          <Boom message="failed at https://relay.example/remote#vk1secret-token?auth=123" />
        </AppErrorBoundary>,
      );
    });

    const alert = host.querySelector('[role="alert"]');
    expect(alert).not.toBeNull();
    expect(host.textContent).toContain("界面发生未预期错误");
    const detail = host.querySelector(".app-crash-detail")?.textContent ?? "";
    expect(detail).toContain("Error: failed at https://relay.example/remote");
    expect(detail).not.toContain("vk1secret-token");
    expect(detail).not.toContain("auth=123");

    const buttons = Array.from(host.querySelectorAll("button"));
    const copyBtn = buttons.find(b => b.textContent === "复制错误信息")!;
    const reloadBtn = buttons.find(b => b.textContent === "重新加载")!;

    await act(async () => {
      copyBtn.click();
      await Promise.resolve();
    });
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(copyBtn.textContent).toBe("已复制错误信息");

    act(() => { reloadBtn.click(); });
    expect(onReload).toHaveBeenCalledTimes(1);
  });

  it("bounds long messages and stack lines", () => {
    const err = new Error("x".repeat(400));
    err.stack = ["Error: x", ...Array.from({ length: 12 }, (_, i) => `    at frame${i} (http://127.0.0.1:1420/a.js?token=abc:${i}:1)`)].join("\n");
    const report = formatErrorReport(err);
    const lines = report.split("\n");
    expect(lines.length).toBeLessThanOrEqual(6);
    expect(lines[0].length).toBeLessThanOrEqual(260);
    expect(report).not.toContain("token=abc");
  });
});
