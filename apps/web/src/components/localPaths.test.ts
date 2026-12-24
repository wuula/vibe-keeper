import { describe, expect, it } from "vitest";
import { MAX_PATH_CANDIDATES, codePath, linkPath, localPathCandidates, mentionedLocalPaths, resolveLocalPath, textPaths } from "./localPaths";

describe("ADR0491 local path detection", () => {
  it("accepts local Markdown link targets and rejects web links", () => {
    expect(linkPath("out/chart.png")).toBe("out/chart.png");
    expect(linkPath("/Users/a/my%20file.md")).toBe("/Users/a/my file.md");
    expect(linkPath("file:///Users/a/b.png")).toBe("/Users/a/b.png");
    expect(linkPath("file:///C:/work/b.png")).toBe("C:/work/b.png");
    expect(linkPath("src/a.ts:42")).toBe("src/a.ts");
    expect(linkPath("C:\\work\\a.png")).toBe("C:\\work\\a.png");
    for (const url of ["https://x.dev/a.png", "mailto:a@b.c", "#top", "?q=1", "//cdn/x.png", "javascript:alert(1)", ""]) {
      expect(linkPath(url), url).toBeNull();
    }
  });

  it("treats inline code as a path only when the whole code looks like one", () => {
    expect(codePath("/Users/a/out/chart.png")).toBe("/Users/a/out/chart.png");
    expect(codePath("~/.zshrc")).toBe("~/.zshrc");
    expect(codePath("./out/a.png")).toBe("./out/a.png");
    expect(codePath("src/components/App.tsx:12:3")).toBe("src/components/App.tsx");
    expect(codePath("docs/a.md#L10-L20")).toBe("docs/a.md");
    expect(codePath("chart.png")).toBe("chart.png");
    expect(codePath("README.md")).toBe("README.md");
    expect(codePath("preview_v9.mp4")).toBe("preview_v9.mp4");
    for (const code of ["npm run build", "console.log", "Node.js", "1.2.3", "owner/repo", "https://x.dev/a.png", "a//b.png", "/usr/bin", ".env", "fn()"]) {
      expect(codePath(code), code).toBeNull();
    }
  });

  it("finds prefixed paths in plain text and ignores URLs and ordinary words", () => {
    const text = "图片在 /Users/a/out/chart.png，代码见 ./src/a.ts:12 和 ~/notes/x.md。";
    expect(textPaths(text).map(match => match.path)).toEqual(["/Users/a/out/chart.png", "./src/a.ts", "~/notes/x.md"]);
    expect(text.slice(textPaths(text)[1].start, textPaths(text)[1].end)).toBe("./src/a.ts:12");
    expect(textPaths("Saved to C:\\work\\out.png.").map(match => match.path)).toEqual(["C:\\work\\out.png"]);
    for (const text of ["see https://x.dev/a.png", "and/or.txt", "ratio 1/2.5", "version 1.2.3", "/usr/bin is a directory", "src/a.ts"]) {
      expect(textPaths(text), text).toEqual([]);
    }
  });

  it("resolves relative paths against the session directory", () => {
    expect(resolveLocalPath("/tmp/a.png", null)).toBe("/tmp/a.png");
    expect(resolveLocalPath("~/a.png", null)).toBe("~/a.png");
    expect(resolveLocalPath("out/a.png", "/Users/a/proj")).toBe("/Users/a/proj/out/a.png");
    expect(resolveLocalPath("./out/../img/a.png", "/Users/a/proj/")).toBe("/Users/a/proj/img/a.png");
    expect(resolveLocalPath("..\\b.md", "C:\\work\\proj")).toBe("C:\\work\\b.md");
    expect(resolveLocalPath("a.png", null)).toBeNull();
    expect(resolveLocalPath("a.png", "relative/dir")).toBeNull();
  });

  it("ADR0504: tries folders of paths the conversation named after the session directory", () => {
    const project = "/Users/a/demo/projects/20260101_demo";
    const older = `渲染好了：[check.jpg](file://${project}/drafts/build_v9/check.jpg)`;
    const newer = "正在导出 `final/final.mp4` 与 `final/cover.jpg`";
    expect(mentionedLocalPaths(older)).toEqual([`${project}/drafts/build_v9/check.jpg`]);
    expect(mentionedLocalPaths("见 [a](file:///Users/a/my%20dir/a.png) 和 ~/x/b.md")).toEqual(["/Users/a/my dir/a.png", "~/x/b.md"]);
    expect(localPathCandidates("final/cover.jpg", "/Users/a/demo", [older, newer])).toEqual([
      "/Users/a/demo/final/cover.jpg",
      `${project}/drafts/build_v9/final/cover.jpg`,
      `${project}/drafts/final/cover.jpg`,
      `${project}/final/cover.jpg`,
      "/Users/a/demo/projects/final/cover.jpg",
    ]);
    expect(localPathCandidates("preview_v9.mp4", "/Users/a/demo/", [`[v9](file://${project}/drafts/preview_v9.mp4)`])).toEqual([
      "/Users/a/demo/preview_v9.mp4",
      `${project}/drafts/preview_v9.mp4`,
      `${project}/preview_v9.mp4`,
      "/Users/a/demo/projects/preview_v9.mp4",
    ]);
  });

  it("ADR0504: keeps absolute paths, limits outside folders and the candidate count", () => {
    expect(localPathCandidates("/tmp/a.png", "/Users/a", ["/x/y/z.png"])).toEqual(["/tmp/a.png"]);
    expect(localPathCandidates("a.png", null, ["输出 /data/runs/7/out/x.png"])).toEqual(["/data/runs/7/out/a.png", "/data/runs/7/a.png", "/data/runs/a.png"]);
    expect(localPathCandidates("a.png", null, [])).toEqual([]);
    const many = Array.from({ length: 30 }, (_, index) => `/Users/a/p/d${index}/x.png`).join(" ");
    expect(localPathCandidates("a.png", "/Users/a/p", [many])).toHaveLength(MAX_PATH_CANDIDATES);
  });
});
