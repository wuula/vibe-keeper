import { describe, expect, it } from "vitest";
import { vscodeLineKeymap } from "./codeView";

describe("ADR0460 codeView VS Code line keybindings", () => {
  it("registers all standard VS Code line editing shortcuts", () => {
    const keys = vscodeLineKeymap.map(binding => binding.key);
    expect(keys).toEqual([
      "Mod-/",
      "Alt-ArrowUp",
      "Alt-ArrowDown",
      "Shift-Alt-ArrowUp",
      "Shift-Alt-ArrowDown",
      "Mod-Shift-k",
      "Mod-Enter",
    ]);
  });
});
