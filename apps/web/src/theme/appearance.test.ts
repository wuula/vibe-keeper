// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

async function freshModule() {
  vi.resetModules();
  return import("./appearance");
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.doUnmock("@tauri-apps/api/window");
  localStorage.clear();
  delete document.documentElement.dataset.theme;
  document.documentElement.style.colorScheme = "";
});

describe("appearance (ADR0497)", () => {
  it("always paints light, whatever the system scheme or a leftover cached choice", async () => {
    vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener: () => undefined }));
    localStorage.setItem("vibe.appearance", "dark");
    const { startAppearance } = await freshModule();
    startAppearance();
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(document.documentElement.style.colorScheme).toBe("light");
    expect(localStorage.getItem("vibe.appearance")).toBeNull();
  });

  it("pins the Desktop window chrome to light", async () => {
    const setTheme = vi.fn(() => Promise.resolve());
    vi.doMock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTheme }) }));
    vi.stubGlobal("__TAURI_INTERNALS__", {});
    const { startAppearance } = await freshModule();
    startAppearance();
    await vi.waitFor(() => expect(setTheme).toHaveBeenCalledWith("light"));
  });

  it("leaves native chrome alone outside Desktop", async () => {
    const setTheme = vi.fn(() => Promise.resolve());
    vi.doMock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTheme }) }));
    const { startAppearance } = await freshModule();
    startAppearance();
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(setTheme).not.toHaveBeenCalled();
  });

  it("still paints when the Desktop window handle is unavailable", async () => {
    vi.doMock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => { throw new Error("no metadata"); } }));
    vi.stubGlobal("__TAURI_INTERNALS__", {});
    const { startAppearance } = await freshModule();
    expect(() => startAppearance()).not.toThrow();
    expect(document.documentElement.dataset.theme).toBe("light");
  });
});
