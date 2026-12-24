// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { TerminalNotices } from "./TerminalNotices";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
test("one reconnect action preserves unknown input across recovery and ended state hides tool-exit duplication", async () => {
  const container = document.createElement("div");
  const root = createRoot(container);
  const reconnect = vi.fn(); const discard = vi.fn();
  const props = { connectionLost: true, hostError: true, error: "read failed", inputRejection: null, historyGap: true,
    toolExitNotice: false, ended: false, unconfirmed: "possibly delivered", inputPending: true, reconnect, discard };
  try {
    await act(async () => root.render(<TerminalNotices {...props} />));
    const buttons = Array.from(container.querySelectorAll("button"));
    expect(buttons.filter(node => node.textContent === "重连读取")).toHaveLength(1);
    expect(container.textContent).not.toContain("read failed");
    await act(async () => buttons[0].click()); expect(reconnect).toHaveBeenCalledOnce();
    expect(container.querySelector("textarea")?.value).toBe("possibly delivered");
    expect(buttons[1].disabled).toBe(true);
    await act(async () => root.render(<TerminalNotices {...props} connectionLost={false} hostError={false} error={null} ended toolExitNotice />));
    expect(container.querySelector("textarea")?.value).toBe("possibly delivered");
    expect(container.textContent).not.toContain("重连读取");
    expect(container.textContent).not.toContain("AI 工具已退出");
    expect(container.textContent).toContain("历史输出保留");
    expect(container.querySelector("details")?.open).toBe(false);
    expect(discard).not.toHaveBeenCalled();
  } finally { await act(async () => root.unmount()); }
});

test("exiting notice yields to the exited and ended notices", async () => {
  const container = document.createElement("div");
  const root = createRoot(container);
  const props = { connectionLost: false, hostError: false, error: null, inputRejection: null, historyGap: false,
    toolExitNotice: false, toolExiting: true, ended: false, unconfirmed: "", inputPending: false, reconnect: vi.fn(), discard: vi.fn() };
  try {
    await act(async () => root.render(<TerminalNotices {...props} />));
    expect(container.textContent).toBe("AI 工具正在退出…");
    expect(container.querySelector("[role=status]")).not.toBeNull();
    await act(async () => root.render(<TerminalNotices {...props} toolExitNotice />));
    expect(container.textContent).toBe("AI 工具已退出，可继续输入命令。");
    await act(async () => root.render(<TerminalNotices {...props} ended />));
    expect(container.textContent).not.toContain("正在退出");
    await act(async () => root.render(<TerminalNotices {...props} toolExiting={false} />));
    expect(container.childElementCount).toBe(0);
  } finally { await act(async () => root.unmount()); }
});
