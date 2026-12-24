import { describe, expect, it } from "vitest";
import { filterCommands, parseQuickOpenQuery, type CommandPaletteItem } from "./QuickOpen";

describe("QuickOpen & Command Palette (ADR0459/ADR0460)", () => {
  it("parses command, line and file queries", () => {
    expect(parseQuickOpenQuery(">")).toEqual({ kind: "command", query: "" });
    expect(parseQuickOpenQuery(">  toggle wrap ")).toEqual({ kind: "command", query: "toggle wrap" });
    expect(parseQuickOpenQuery(":42")).toEqual({ kind: "line", line: 42 });
    expect(parseQuickOpenQuery(":42:8")).toEqual({ kind: "line", line: 42, column: 8 });
    expect(parseQuickOpenQuery("src/app.ts:12:3")).toEqual({ kind: "file", query: "src/app.ts", position: { line: 12, column: 3 } });
    expect(parseQuickOpenQuery("README.md")).toEqual({ kind: "file", query: "README.md" });
  });

  it("filters enabled commands fuzzily and keeps order when empty", () => {
    const items: CommandPaletteItem[] = [
      { id: "a", category: "视图", label: "切换左侧边栏", run: () => {} },
      { id: "b", category: "编辑器", label: "切换自动换行", run: () => {} },
      { id: "c", category: "编辑器", label: "禁用项", disabled: true, run: () => {} },
    ];
    expect(filterCommands(items, "").map(row => row.item.id)).toEqual(["a", "b"]);
    expect(filterCommands(items, "换行").map(row => row.item.id)).toEqual(["b"]);
  });
});
