import { describe, expect, it } from "vitest";
import { extractTerminalBlocks } from "./terminalBlocks";

describe("ADR0462 terminal command blocks", () => {
  it("groups prompt lines and outputs into reverse-chronological blocks", () => {
    const lines = [
      "user@mac repo % cargo test",
      "running 3 tests",
      "test result: ok. 3 passed",
      "",
      "~/repo ❯ npm run build",
      "vite build done",
    ];
    const blocks = extractTerminalBlocks(lines);
    expect(blocks).toHaveLength(2);
    expect(blocks[0].command).toBe("npm run build");
    expect(blocks[0].output).toBe("vite build done");
    expect(blocks[1].command).toBe("cargo test");
    expect(blocks[1].lineCount).toBe(2);
    expect(blocks[1].preview).toBe("running 3 tests");
  });

  it("supports explicit OSC 133 marker lines", () => {
    const blocks = extractTerminalBlocks(["custom-prompt> echo hi", "hi"], new Set([10]), 10);
    expect(blocks).toHaveLength(1);
    expect(blocks[0].startLine).toBe(10);
    expect(blocks[0].output).toBe("hi");
  });
});
