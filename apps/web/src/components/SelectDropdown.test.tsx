// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SelectDropdown } from "./SelectDropdown";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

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
});

describe("SelectDropdown (ADR0552)", () => {
  it("renders grouped two-line options, selects an item, and clamps within a narrow viewport", () => {
    const onChange = vi.fn();
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 320 });
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 568 });
    act(() => {
      root.render(
        <SelectDropdown
          label="项目目录"
          value="ws:1"
          placeholder="选择目录"
          groups={[
            {
              label: "工作空间目录",
              options: [
                { value: "ws:1", label: "alpha-ws", detail: "/Users/dev/very/long/path/alpha-ws" },
                { value: "ws:2", label: "offline-ws（不可用）", detail: "/Users/dev/offline", disabled: true },
              ],
            },
            {
              label: "最近打开的目录",
              options: [
                { value: "recent:1", label: "beta", detail: "/Users/dev/beta" },
              ],
            },
          ]}
          onChange={onChange}
        />,
      );
    });

    const trigger = host.querySelector<HTMLButtonElement>('button[role="combobox"]')!;
    expect(trigger.textContent).toBe("alpha-ws");
    expect(trigger.getAttribute("data-value")).toBe("ws:1");
    trigger.getBoundingClientRect = () =>
      ({ left: 16, right: 304, top: 120, bottom: 162, width: 288, height: 42, x: 16, y: 120, toJSON: () => ({}) });

    act(() => trigger.click());

    const listbox = document.body.querySelector<HTMLDivElement>('[role="listbox"]')!;
    expect(listbox).not.toBeNull();
    expect(listbox.querySelectorAll('[role="group"]')).toHaveLength(2);
    expect(listbox.querySelectorAll('[role="option"]')).toHaveLength(3);
    expect(Number.parseFloat(listbox.parentElement!.style.width)).toBeLessThanOrEqual(320 - 24);
    expect(Number.parseFloat(listbox.parentElement!.style.maxHeight)).toBeLessThanOrEqual(Math.floor(568 * 0.46));

    const disabledOption = listbox.querySelector<HTMLButtonElement>('[data-value="ws:2"]')!;
    expect(disabledOption.disabled).toBe(true);

    const betaOption = listbox.querySelector<HTMLButtonElement>('[data-value="recent:1"]')!;
    act(() => betaOption.click());
    expect(onChange).toHaveBeenCalledWith("recent:1");
    expect(document.body.querySelector('[role="listbox"]')).toBeNull();
  });

  it("flips upward when near the bottom of the viewport and closes on Escape without bubbling", () => {
    const onChange = vi.fn();
    const outerKeyDown = vi.fn();
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 390 });
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 500 });
    document.body.addEventListener("keydown", outerKeyDown);

    act(() => {
      root.render(
        <SelectDropdown
          label="模型配置（可选）"
          value=""
          options={[
            { value: "", label: "本机默认配置" },
            { value: "c1:0", label: "日常配置", detail: "claude-sonnet-4-5" },
          ]}
          onChange={onChange}
        />,
      );
    });

    const trigger = host.querySelector<HTMLButtonElement>('button[role="combobox"]')!;
    trigger.getBoundingClientRect = () =>
      ({ left: 20, right: 370, top: 430, bottom: 472, width: 350, height: 42, x: 20, y: 430, toJSON: () => ({}) });

    act(() => trigger.click());
    const listbox = document.body.querySelector<HTMLDivElement>('[role="listbox"]')!;
    expect(listbox.parentElement!.style.bottom).not.toBe("");
    expect(listbox.parentElement!.style.top).toBe("");

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    expect(document.body.querySelector('[role="listbox"]')).toBeNull();
    expect(outerKeyDown).not.toHaveBeenCalled();
    document.body.removeEventListener("keydown", outerKeyDown);
  });
});
