// @vitest-environment jsdom
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import { ProjectFiles } from "./ProjectFiles";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let target = { kind: "terminal" as const, terminal_id: "terminal-1", host_generation: "generation-1" };
const file = (name: string) => ({ name: `${name}.txt`, relative_path: `${name}.txt`, directory: false, openable: true });

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { target = { ...target, terminal_id: crypto.randomUUID() }; container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.restoreAllMocks(); vi.clearAllMocks(); });
const flush = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
const button = (label: string) => Array.from(document.querySelectorAll("button")).find(element => element.textContent?.trim() === label);

test("labels the project directory panel consistently", async () => {
  invoke.mockResolvedValue({ entries: [], has_more: false });
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  expect(container.querySelector('section[aria-label="项目目录"]')).not.toBeNull();
  expect(container.querySelector(".workspace-panel-heading")).toBeNull();
  expect(row("")?.getAttribute("aria-label")).toBe("project");
  expect(row("")?.getAttribute("aria-level")).toBe("1");
  expect(container.querySelector('input[type="search"]')).toBeNull();
  expect(container.textContent).not.toContain("项目文件");
});

test("loads a fresh range and preserves loaded pages on refresh", async () => {
  const files = Array.from({ length: 250 }, (_, index) => file(`file-${index}`));
  invoke.mockImplementation(async (_command: string, { request }: { request: { offset: number; limit: number } }) => ({
    entries: files.slice(request.offset, request.offset + request.limit), has_more: request.offset + request.limit < files.length, snapshot_id: "snapshot-1",
  }));
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  expect(row("file-199.txt")).toBeDefined();
  expect(row("file-200.txt")).toBeUndefined();
  await click(button("加载更多"));
  expect(row("file-249.txt")).toBeDefined();
  expect(button("加载更多")).toBeUndefined();
  expect(invoke).toHaveBeenLastCalledWith("workspace_files", { request: expect.objectContaining({ target, relative_path: "", offset: 0, limit: 400, hide_noise: false, refresh: true }) });
  await click(row("file-249.txt"));
  await click(container.querySelector<HTMLButtonElement>('[aria-label="刷新文件树"]'));
  expect(row("file-249.txt")?.getAttribute("aria-selected")).toBe("true");
  expect(button("加载更多")).toBeUndefined();
  expect(invoke).toHaveBeenLastCalledWith("workspace_files", { request: expect.objectContaining({ offset: 0, limit: 250, refresh: true }) });
});

const directory = { name: "src", relative_path: "src", directory: true, openable: false };
const nested = { name: "main.ts", relative_path: "src/main.ts", directory: false, openable: true };
function mockTree() {
  invoke.mockImplementation(async (command: string, args: { request: { relative_path: string } }) => {
    if (command !== "workspace_files") return { accepted: true };
    return { entries: args.request.relative_path === "src" ? [nested] : [directory, file("README"), { ...file("unavailable"), openable: false }], has_more: false, snapshot_id: "snapshot-1" };
  });
}
const row = (path: string) => Array.from(container.querySelectorAll<HTMLElement>('[role="treeitem"]')).find(element => element.dataset.filePath === path);
const click = (element: HTMLElement | undefined | null) => act(async () => { element?.click(); await new Promise(resolve => setTimeout(resolve, 0)); });
// ADR0489: rows carry no "⋯" button; the menu opens by right-click (or Shift+F10).
const openMenu = (element: HTMLElement | undefined | null) => act(async () => { element?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 10, clientY: 10 })); await new Promise(resolve => setTimeout(resolve, 0)); });

test("context menus float outside the tree at pointer coordinates and Escape restores the row", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  const entry = row("README.txt")!;
  const scroll = container.querySelector<HTMLElement>(".project-file-scroll")!;
  scroll.scrollTop = 40;
  await act(async () => entry.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 120, clientY: 160 })));
  const menu = document.querySelector<HTMLElement>('[role="menu"]')!;
  expect(menu.parentElement).toBe(document.body);
  expect(menu.style.left).toBe("120px");
  expect(menu.style.top).toBe("160px");
  expect(menu.contains(document.activeElement)).toBe(true);
  expect(scroll.scrollTop).toBe(40);
  await act(async () => document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(entry);
  expect(scroll.scrollTop).toBe(40);
  expect(invoke.mock.calls.every(([command]) => command === "workspace_files")).toBe(true);
});

test("menus clamp to the viewport, rows have no menu button, and keyboard invocation uses the row bounds", async () => {
  mockTree();
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(40, 50, 200, 160));
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  const entry = row("README.txt")!;
  await act(async () => entry.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: window.innerWidth - 1, clientY: window.innerHeight - 1 })));
  let menu = document.querySelector<HTMLElement>('[role="menu"]')!;
  expect(menu.style.left).toBe(`${window.innerWidth - 208}px`);
  expect(menu.style.top).toBe(`${window.innerHeight - 168}px`);
  await click(button("关闭文件菜单"));
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(entry.querySelector("button")).toBeNull();
  await act(async () => entry.dispatchEvent(new KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true })));
  menu = document.querySelector<HTMLElement>('[role="menu"]')!;
  expect(menu.style.top).toBe("210px");
  await act(async () => document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true })));
  expect(document.activeElement?.textContent).toBe("关闭文件菜单");
  await act(async () => document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true })));
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(entry);
});

test("outside pointer and focus dismissal never steal focus or execute actions", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  const trigger = row("README.txt")!;
  await click(container.querySelector<HTMLElement>('[aria-label="筛选文件"]'));
  const filter = container.querySelector<HTMLInputElement>('input[type="search"]')!;
  await openMenu(trigger);
  await act(async () => {
    filter.dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }));
    filter.focus();
  });
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(filter);
  await openMenu(trigger);
  await act(async () => filter.focus());
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(filter);
  expect(invoke.mock.calls.every(([command]) => command === "workspace_files")).toBe(true);
});

test("menus dismiss on external scrolling resize and blur but keep their own scroll and clean up on unmount", async () => {
  mockTree();
  const added = vi.spyOn(document, "addEventListener");
  const removed = vi.spyOn(document, "removeEventListener");
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  const trigger = row("README.txt")!;
  for (const event of ["scroll", "resize", "blur"]) {
    await openMenu(trigger);
    await act(async () => document.querySelector('[role="menu"]')!.dispatchEvent(new Event("scroll")));
    expect(document.querySelector('[role="menu"]')).not.toBeNull();
    const scroll = container.querySelector<HTMLElement>(".project-file-scroll")!;
    await act(async () => scroll.dispatchEvent(new Event("scroll")));
    expect(document.querySelector('[role="menu"]')).not.toBeNull();
    await act(async () => {
      if (event === "scroll") { scroll.scrollTop += 10; scroll.dispatchEvent(new Event(event)); }
      else window.dispatchEvent(new Event(event));
    });
    expect(document.querySelector('[role="menu"]')).toBeNull();
  }
  await openMenu(trigger);
  const listeners = added.mock.calls.filter(([name]) => ["pointerdown", "focusin", "scroll"].includes(name));
  await act(async () => root.render(null));
  expect(document.querySelector('[role="menu"]')).toBeNull();
  for (const [name, listener, options] of listeners) expect(removed.mock.calls.some(([removedName, removedListener, removedOptions]) => removedName === name && removedListener === listener && removedOptions === options)).toBe(true);
});

test("menus in native dialogs stay in their modal top layer", async () => {
  mockTree();
  await act(async () => root.render(<dialog open><ProjectFiles target={target} directory="/project" /></dialog>));
  await flush();
  await openMenu(row("README.txt"));
  const menu = document.querySelector('[role="menu"]')!;
  expect(menu.parentElement).toBe(container.querySelector("dialog"));
  expect(menu.closest(".project-files")).toBeNull();
  expect(menu.contains(document.activeElement)).toBe(true);
});

test("restores expanded directories selection and scroll without reading on reopen and isolates generations", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  await click(row("src"));
  await click(row("src/main.ts"));
  expect(row("src/main.ts")?.getAttribute("aria-selected")).toBe("true");
  const scroll = container.querySelector<HTMLElement>(".project-file-scroll")!;
  scroll.scrollTop = 85;
  await act(async () => scroll.dispatchEvent(new Event("scroll", { bubbles: true })));
  const reads = invoke.mock.calls.length;
  await act(async () => root.render(null));
  await act(async () => root.render(<ProjectFiles target={{ ...target }} directory="/project" />));
  await flush();
  expect(row("src/main.ts")?.getAttribute("aria-selected")).toBe("true");
  expect(container.querySelector(".project-file-scroll")?.scrollTop).toBe(85);
  expect(invoke.mock.calls.length).toBe(reads);
  await act(async () => root.render(<ProjectFiles target={{ ...target, host_generation: "new-generation" }} directory="/project" />));
  await flush();
  expect(row("src/main.ts")).toBeUndefined();
});

test("filters only loaded entries with ancestors and never requests more files", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  await click(row("src"));
  const reads = invoke.mock.calls.length;
  await click(container.querySelector<HTMLElement>('[aria-label="筛选文件"]'));
  const filter = container.querySelector<HTMLInputElement>('input[type="search"]')!;
  expect(filter).not.toBeNull();
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(filter, "main");
    filter.dispatchEvent(new Event("input", { bubbles: true }));
  });
  expect(row("src")).toBeDefined();
  expect(row("src/main.ts")).toBeDefined();
  expect(row("README.txt")).toBeUndefined();
  expect(invoke.mock.calls.length).toBe(reads);
  expect(container.textContent).not.toContain("仅过滤已加载条目");
  expect(document.activeElement).toBe(filter);
  await click(container.querySelector<HTMLElement>('[aria-label="筛选文件"]'));
  expect(container.querySelector('input[type="search"]')).toBeNull();
  expect(row("README.txt")).toBeDefined();
  expect(invoke.mock.calls.length).toBe(reads);
});

test("keyboard navigation selects and expands without opening files or writing terminal input", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  const key = async (path: string, value: string) => act(async () => { row(path)?.dispatchEvent(new KeyboardEvent("keydown", { key: value, bubbles: true })); await new Promise(resolve => setTimeout(resolve, 0)); });
  await key("src", "ArrowRight");
  expect(row("src/main.ts")).toBeDefined();
  await key("src", "ArrowDown");
  expect(row("src/main.ts")?.getAttribute("aria-selected")).toBe("true");
  await key("src/main.ts", "ArrowLeft");
  expect(row("src")?.getAttribute("aria-selected")).toBe("true");
  expect(invoke.mock.calls.every(([command]) => command === "workspace_files")).toBe(true);
});

test("unavailable files can still copy paths and reveal directories", async () => {
  mockTree();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  await act(async () => root.render(<ProjectFiles target={target} directory={"C:\\project"} />));
  await flush();
  await click(row("unavailable.txt"));
  expect(container.querySelector(".project-file-selection")).toBeNull();
  await openMenu(row("unavailable.txt"));
  await click(button("复制完整路径"));
  expect(writeText).toHaveBeenCalledWith("C:\\project\\unavailable.txt");
  await openMenu(row("unavailable.txt"));
  await click(button("在系统文件管理器中显示"));
  expect(invoke).toHaveBeenCalledWith("workspace_reveal_file", { request: { target, relative_path: "unavailable.txt" } });
  expect(invoke.mock.calls.some(([command]) => command === "workspace_open_file" || command === "workspace_input")).toBe(false);
});

test("Open With is an explicit file action and cancellation is not a failed open", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  invoke.mockImplementation(async () => ({ accepted: false, cancelled: true }));
  await openMenu(row("README.txt"));
  expect(button("打开方式…")).toBeDefined();
  await click(button("打开方式…"));
  expect(invoke).toHaveBeenCalledWith("workspace_open_file_with", { request: { target, relative_path: "README.txt" } });
  expect(container.textContent).toContain("已取消打开方式");
  expect(container.textContent).not.toContain("系统操作未确认");
  expect(invoke.mock.calls.some(([command]) => command === "workspace_open_file" || command === "workspace_input")).toBe(false);
});

test("Open With respects unavailable entries and directories and never falls back on failure", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  await openMenu(row("src"));
  expect(button("打开方式…")).toBeUndefined();
  await click(button("关闭文件菜单"));
  await openMenu(row("unavailable.txt"));
  expect(button("打开方式…")?.disabled).toBe(true);
  await click(button("打开方式…"));
  expect(invoke.mock.calls.every(([command]) => command === "workspace_files")).toBe(true);
  await click(button("关闭文件菜单"));
  invoke.mockRejectedValue(new Error("not confirmed"));
  await openMenu(row("README.txt"));
  await click(button("打开方式…"));
  expect(container.textContent).toContain("系统操作未确认");
  await flush();
  expect(invoke.mock.calls.filter(([command]) => command === "workspace_open_file_with")).toHaveLength(1);
  expect(invoke.mock.calls.some(([command]) => command === "workspace_open_file" || command === "workspace_input")).toBe(false);
});

test.each([".gitignore", ".DS_Store", "Dockerfile", "unknown.custom", "script.sh", "program.exe"])("all file names can open by either menu or double-click: %s", async name => {
  invoke.mockImplementation(async (command: string) => command === "workspace_files"
    ? { entries: [{ name, relative_path: name, directory: false, openable: true }], has_more: false }
    : { accepted: true, cancelled: false });
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  await openMenu(row(name));
  expect(button("用默认应用打开")?.disabled).toBe(false);
  expect(button("打开方式…")?.disabled).toBe(false);
  await click(button("用默认应用打开"));
  expect(invoke).toHaveBeenCalledWith("workspace_open_file", { request: { target, relative_path: name } });
  await openMenu(row(name));
  await click(button("打开方式…"));
  expect(invoke).toHaveBeenCalledWith("workspace_open_file_with", { request: { target, relative_path: name } });
  await act(async () => { row(name)?.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); await new Promise(resolve => setTimeout(resolve, 0)); });
  expect(invoke.mock.calls.filter(([command]) => command === "workspace_open_file")).toHaveLength(2);
  expect(invoke.mock.calls.some(([command]) => command === "workspace_input")).toBe(false);
  expect(container.textContent).not.toContain("脚本和可执行文件不在此打开");
});

test("pending application selection cannot be submitted twice and unmount ignores late cancellation", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  let finish!: (value: unknown) => void;
  invoke.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  await openMenu(row("README.txt"));
  await click(button("打开方式…"));
  expect(container.textContent).toContain("请在系统窗口中选择打开应用");
  await openMenu(row("README.txt"));
  expect(button("打开方式…")?.disabled).toBe(true);
  await click(button("打开方式…"));
  expect(invoke.mock.calls.filter(([command]) => command === "workspace_open_file_with")).toHaveLength(1);
  await act(async () => root.render(null));
  await act(async () => finish({ accepted: false, cancelled: true }));
  expect(container.textContent).toBe("");
  expect(document.querySelector('[role="menu"]')).toBeNull();
});

test("late responses after target switch never populate the new tree", async () => {
  let resolveOld!: (value: unknown) => void;
  invoke.mockImplementation((_command: string, args: { request: { target: typeof target } }) => args.request.target.host_generation === "generation-1"
    ? new Promise(resolve => { resolveOld = resolve; })
    : Promise.resolve({ entries: [file("new")], has_more: false }));
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await act(async () => root.render(<ProjectFiles target={{ ...target, host_generation: "new-generation" }} directory="/project" />));
  await flush();
  await act(async () => resolveOld({ entries: [file("stale")], has_more: false }));
  expect(container.textContent).toContain("new.txt");
  expect(container.textContent).not.toContain("stale.txt");
});

test("StrictMode and reopening a pending directory never leave the tree stuck", async () => {
  mockTree();
  await act(async () => root.render(<StrictMode><ProjectFiles target={target} directory="/project" /></StrictMode>));
  await flush();
  expect(row("src")).toBeDefined();
  let resolveChild!: (value: unknown) => void;
  invoke.mockImplementationOnce(() => new Promise(resolve => { resolveChild = resolve; }));
  await click(row("src"));
  await act(async () => root.render(null));
  await act(async () => resolveChild({ entries: [file("stale")], has_more: false }));
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  expect(row("src/main.ts")).toBeDefined();
  expect(container.textContent).not.toContain("stale.txt");
});

test("refresh preserves expanded paths and filters do not fetch collapsed descendants", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  await click(row("src"));
  await click(container.querySelector<HTMLElement>('[aria-label="刷新文件树"]'));
  expect(row("src/main.ts")).toBeDefined();
  expect(row("src")?.getAttribute("aria-expanded")).toBe("true");
  expect(invoke.mock.calls.filter(([command]) => command === "workspace_files").slice(-2).every(([, args]) => args.request.refresh)).toBe(true);
  expect(container.querySelector('input[type="checkbox"]')).toBeNull();
  expect(invoke.mock.calls.filter(([command]) => command === "workspace_files").every(([, args]) => args.request.hide_noise === false)).toBe(true);
});

test("copy failure and unconfirmed system actions are reported without automatic retry", async () => {
  mockTree();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: vi.fn().mockRejectedValue(new Error("denied")) } });
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  await openMenu(row("README.txt"));
  await click(button("复制相对路径"));
  expect(container.textContent).toContain("无法访问剪贴板");
  invoke.mockImplementation(async () => { throw new Error("unconfirmed"); });
  await openMenu(row("README.txt"));
  await click(button("在系统文件管理器中显示"));
  expect(container.textContent).toContain("系统操作未确认");
  await flush();
  expect(invoke.mock.calls.filter(([command]) => command === "workspace_reveal_file")).toHaveLength(1);
});

test("failed pagination keeps the tree and retries only that directory without mixing snapshots", async () => {
  const other = { ...directory, name: "other", relative_path: "other" };
  let files = Array.from({ length: 450 }, (_, index) => ({ ...file(`file-${index}`), relative_path: `src/file-${index}.txt` }));
  let fail = false;
  invoke.mockImplementation(async (_command: string, { request }: { request: { relative_path: string; offset: number; limit: number; refresh: boolean } }) => {
    if (request.relative_path === "src" && fail) throw new Error("snapshot expired");
    const all = request.relative_path === "" ? [directory, other] : request.relative_path === "src" ? files : [{ ...nested, relative_path: "other/kept.ts" }];
    return { entries: all.slice(request.offset, request.offset + request.limit), has_more: request.offset + request.limit < all.length, snapshot_id: "fresh" };
  });
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush(); await click(row("src")); await click(row("other")); await click(row("src/file-100.txt"));
  const scroll = container.querySelector<HTMLElement>(".project-file-scroll")!;
  scroll.scrollTop = 100;
  await act(async () => scroll.dispatchEvent(new Event("scroll", { bubbles: true })));
  const reads = invoke.mock.calls.length;
  fail = true;
  await click(button("加载更多"));
  expect(container.textContent).toContain("已保留原列表");
  expect(row("src/file-199.txt")).toBeDefined();
  expect(row("other/kept.ts")).toBeDefined();
  await flush();
  expect(invoke.mock.calls).toHaveLength(reads + 1);
  fail = false;
  files = files.slice(1);
  await click(button("重试"));
  expect(row("src/file-0.txt")).toBeUndefined();
  expect(row("src/file-400.txt")).toBeDefined();
  expect(row("src/file-100.txt")?.getAttribute("aria-selected")).toBe("true");
  expect(scroll.scrollTop).toBe(100);
  expect(row("other/kept.ts")).toBeDefined();
  expect(invoke.mock.calls.slice(reads).every(([, args]) => args.request.relative_path === "src" && args.request.refresh && args.request.offset === 0 && args.request.limit === 400)).toBe(true);
});

test("stale reopen refreshes visible directories, preserves selection, and never polls while closed", async () => {
  let now = 100_000;
  vi.spyOn(Date, "now").mockImplementation(() => now);
  let changed = false;
  invoke.mockImplementation(async (_command: string, { request }: { request: { relative_path: string } }) => ({
    entries: request.relative_path === "src" ? [nested, ...(changed ? [{ ...file("new"), relative_path: "src/new.txt" }] : [])] : [directory],
    has_more: false, snapshot_id: "snapshot",
  }));
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush(); await click(row("src")); await click(row("src/main.ts"));
  expect(container.querySelector("time")).toBeNull();
  const reads = invoke.mock.calls.length;
  await act(async () => root.render(null));
  now += 15_001; changed = true;
  await flush();
  expect(invoke.mock.calls).toHaveLength(reads);
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush();
  expect(row("src/new.txt")).toBeDefined();
  expect(row("src/main.ts")?.getAttribute("aria-selected")).toBe("true");
  expect(invoke.mock.calls.slice(reads).map(([, args]) => [args.request.relative_path, args.request.refresh])).toEqual([["", true], ["src", true]]);
  expect(container.querySelector("time")).toBeNull();
});

test.each([false, true])("root stays visible with an empty or failed tree without removed actions (failed=%s)", async failed => {
  invoke.mockImplementation(async () => {
    if (failed) throw new Error("unavailable");
    return { entries: [], has_more: false };
  });
  await act(async () => root.render(<ProjectFiles target={target} directory="/project ' $" />));
  await flush();
  expect(row("")?.getAttribute("aria-label")).toBe("project ' $");
  expect(row("")?.getAttribute("title")).toBe("/project ' $");
  expect(row("")?.getAttribute("tabindex")).toBe("0");
  expect(button("复制目录路径")).toBeUndefined();
  expect(button("显示项目目录")).toBeUndefined();
  expect(button("查看改动")).toBeUndefined();
  expect(container.querySelector(".project-file-selection")).toBeNull();
  expect(invoke.mock.calls.every(([command]) => command === "workspace_files")).toBe(true);
});

test("root keyboard navigation and collapsed state survive reopening without extra reads", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="C:\\project\\" />));
  await flush();
  expect(row("")?.getAttribute("aria-label")).toBe("project");
  expect(row("src")?.getAttribute("aria-level")).toBe("2");
  const key = async (path: string, value: string) => act(async () => { row(path)?.dispatchEvent(new KeyboardEvent("keydown", { key: value, bubbles: true })); });
  await key("", "ArrowRight");
  expect(document.activeElement).toBe(row("src"));
  await key("src", "ArrowLeft");
  expect(document.activeElement).toBe(row(""));
  await key("", "ArrowLeft");
  expect(row("src")).toBeUndefined();
  const reads = invoke.mock.calls.length;
  await act(async () => root.render(null));
  await act(async () => root.render(<ProjectFiles target={target} directory="C:\\project\\" />));
  expect(row("")?.getAttribute("aria-expanded")).toBe("false");
  await key("", "ArrowRight");
  expect(row("src")).toBeDefined();
  expect(invoke.mock.calls).toHaveLength(reads);
  await click(row("src"));
  expect(row("src/main.ts")).toBeDefined();
  await click(row(""));
  await click(container.querySelector<HTMLElement>('[aria-label="刷新文件树"]'));
  expect(row("src/main.ts")).toBeUndefined();
  await click(row(""));
  expect(row("src/main.ts")).toBeDefined();
});

test("a late refresh cannot replace a newer tree or continue fetching children", async () => {
  mockTree();
  await act(async () => root.render(<ProjectFiles target={target} directory="/project" />));
  await flush(); await click(row("src"));
  let finish!: (value: unknown) => void;
  invoke.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  await click(container.querySelector<HTMLElement>('[aria-label="刷新文件树"]'));
  invoke.mockResolvedValue({ entries: [file("latest")], has_more: false });
  await click(container.querySelector<HTMLElement>('[aria-label="刷新文件树"]'));
  const reads = invoke.mock.calls.length;
  await act(async () => finish({ entries: [directory], has_more: false }));
  expect(row("latest.txt")).toBeDefined();
  expect(row("src")).toBeUndefined();
  expect(invoke.mock.calls).toHaveLength(reads);
});
