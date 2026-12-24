import { describe, expect, it } from "vitest";
import { draggedWorkspacePath, dropPathText, shellQuotedPath } from "./terminalDrop";

describe("ADR0450 dropping workspace paths on the terminal", () => {
  it("accepts only absolute, single-line paths of bounded length", () => {
    expect(draggedWorkspacePath("/Users/dev/a.ts")).toBe("/Users/dev/a.ts");
    expect(draggedWorkspacePath("C:\\proj\\a.ts")).toBe("C:\\proj\\a.ts");
    expect(draggedWorkspacePath("relative/a.ts")).toBeNull();
    expect(draggedWorkspacePath("/a\nrm -rf /")).toBeNull();
    expect(draggedWorkspacePath(`/${"a".repeat(5000)}`)).toBeNull();
    expect(draggedWorkspacePath("")).toBeNull();
  });

  it("quotes for POSIX shells only when needed", () => {
    expect(shellQuotedPath("/Users/dev/src/main.rs", "macos")).toBe("/Users/dev/src/main.rs");
    expect(shellQuotedPath("/Users/dev/文档/说明.md", "macos")).toBe("/Users/dev/文档/说明.md");
    expect(shellQuotedPath("/Users/dev/My Files/a.ts", "macos")).toBe("'/Users/dev/My Files/a.ts'");
    expect(shellQuotedPath("/tmp/it's $HOME;`x`", "macos")).toBe("'/tmp/it'\\''s $HOME;`x`'");
  });

  it("quotes for Windows shells without letting PowerShell expand", () => {
    expect(shellQuotedPath("C:\\proj\\a.ts", "windows")).toBe("C:\\proj\\a.ts");
    expect(shellQuotedPath("C:\\My Files\\a.ts", "windows")).toBe("\"C:\\My Files\\a.ts\"");
    expect(shellQuotedPath("C:\\a$b\\it's.ts", "windows")).toBe("'C:\\a$b\\it''s.ts'");
  });

  it("adds a trailing space so several drops stay separate", () => {
    expect(dropPathText("/a/b c", "macos")).toBe("'/a/b c' ");
  });
});
