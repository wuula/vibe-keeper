import { describe, expect, it } from "vitest";
import { activeSymbolAtLine, extractSymbols } from "./symbols";

describe("ADR0461 document symbols", () => {
  it("extracts TypeScript, Rust, Python and Markdown symbols", () => {
    const ts = extractSymbols("app.tsx", "export interface User {}\nexport function render() {}\nconst helper = (x: number) => x + 1;\n");
    expect(ts.map(s => [s.kind, s.name, s.line])).toEqual([
      ["interface", "User", 1],
      ["function", "render", 2],
      ["function", "helper", 3],
    ]);

    const rs = extractSymbols("lib.rs", "pub struct Foo {}\nimpl Foo {\n    pub async fn bar() {}\n}\n");
    expect(rs.map(s => [s.kind, s.name, s.line])).toEqual([
      ["struct", "Foo", 1],
      ["impl", "Foo", 2],
      ["function", "bar", 3],
    ]);

    const md = extractSymbols("README.md", "# Top\n```md\n# Ignored\n```\n## Section\n");
    expect(md.map(s => [s.name, s.depth, s.line])).toEqual([
      ["Top", 0, 1],
      ["Section", 1, 5],
    ]);

    const py = extractSymbols("main.py", "class Runner:\n    async def run(self):\n        pass\n");
    expect(py.map(s => [s.kind, s.name])).toEqual([["class", "Runner"], ["function", "run"]]);
  });

  it("finds the enclosing symbol for a cursor line", () => {
    const symbols = extractSymbols("a.ts", "function one() {}\n\n\nfunction two() {}\n");
    expect(activeSymbolAtLine(symbols, 1)?.name).toBe("one");
    expect(activeSymbolAtLine(symbols, 3)?.name).toBe("one");
    expect(activeSymbolAtLine(symbols, 4)?.name).toBe("two");
  });
});
