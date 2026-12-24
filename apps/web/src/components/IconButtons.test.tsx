// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { CopyButton, IconButton, Modal } from "./ui";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.useRealTimers(); });

// ADR0468: icon-only buttons keep the original text as accessible name and hover hint.
test("an icon button names itself, shows a hint and reports a toggle state", async () => {
  const onClick = vi.fn();
  await act(async () => root.render(<IconButton icon="follow" label="跟随最新" pressed onClick={onClick} />));
  const button = container.querySelector("button")!;
  expect(button.getAttribute("aria-label")).toBe("跟随最新");
  expect(button.getAttribute("title")).toBe("跟随最新");
  expect(button.getAttribute("aria-pressed")).toBe("true");
  expect(button.textContent).toBe("");
  expect(button.querySelector("svg.icon")).not.toBeNull();
  await act(async () => button.click());
  expect(onClick).toHaveBeenCalledTimes(1);
});

test("a copy button turns into a check mark after success and reverts", async () => {
  vi.useFakeTimers();
  const copy = vi.fn(async () => true);
  await act(async () => root.render(<CopyButton label="复制命令" copy={copy} />));
  const button = container.querySelector("button")!;
  const icon = () => button.querySelector("path")?.getAttribute("d");
  const copyIcon = icon();
  await act(async () => { button.click(); await Promise.resolve(); });
  expect(copy).toHaveBeenCalledTimes(1);
  expect(button.getAttribute("aria-label")).toBe("已复制");
  expect(button.classList.contains("copied")).toBe(true);
  expect(icon()).not.toBe(copyIcon);
  await act(async () => { vi.advanceTimersByTime(1600); });
  expect(button.getAttribute("aria-label")).toBe("复制命令");
  expect(icon()).toBe(copyIcon);
});

test("a failed copy keeps the copy label", async () => {
  await act(async () => root.render(<CopyButton label="复制配置" copy={async () => false} />));
  const button = container.querySelector("button")!;
  await act(async () => { button.click(); await Promise.resolve(); });
  expect(button.getAttribute("aria-label")).toBe("复制配置");
  expect(button.classList.contains("copied")).toBe(false);
});

test("dialogs close with an SVG icon instead of a × glyph", async () => {
  HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
  await act(async () => root.render(<Modal title="全局设置" onClose={() => undefined}><p>body</p></Modal>));
  const close = container.querySelector(".modal-heading button")!;
  expect(close.getAttribute("aria-label")).toBe("关闭全局设置");
  expect(close.getAttribute("title")).toBe("关闭");
  expect(close.textContent).toBe("");
  expect(close.querySelector("svg.icon")).not.toBeNull();
});
