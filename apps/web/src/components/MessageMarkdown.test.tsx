import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MessageMarkdown, safeMessageUrl } from "./MessageMarkdown";

describe("message Markdown", () => {
  it("renders code, lists and GFM tables without executing HTML or fetching images", () => {
    const text = "# 答案\n\n- 第一项\n\n```ts\nconst value = '<script>';\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n![private](https://example.test/tracker)\n\n<script>alert(1)</script>\n\n[x](javascript:alert%281%29)";
    const html = renderToStaticMarkup(<MessageMarkdown text={text} announce={() => undefined} />);
    expect(html).toContain("<table>");
    expect(html).toContain("<li>第一项</li>");
    expect(html).toContain("复制代码");
    expect(html).toContain("&lt;script&gt;");
    expect(html).not.toContain("<script");
    expect(html).not.toContain("<img");
    expect(html).not.toContain("javascript:");
    expect(html).not.toContain("https://example.test/tracker");
  });
  it("permits explicit web links and rejects local and executable URLs", () => {
    for (const url of ["/v1/logout", "file:///etc/passwd", "data:text/html,hello", "javascript:alert(1)", "//example.test", "vbscript:1"]) expect(safeMessageUrl(url)).toBe("");
    expect(safeMessageUrl("https://example.test/path")).toBe("https://example.test/path");
    const html = renderToStaticMarkup(<MessageMarkdown text="[docs](https://example.test)" announce={() => undefined} />);
    expect(html).toContain('rel="noopener noreferrer"');
  });
  it("ADR0491: only with onOpenPath, local paths become buttons and stay out of hrefs", () => {
    const text = "图在 /Users/a/out/chart.png ，见 `src/a.ts:3` 与 [笔记](notes/x.md)。\n\n![图](./out/b.png) [web](https://example.test) [x](javascript:alert%281%29)\n\n```\n/Users/a/in-code.png\n```";
    const local = renderToStaticMarkup(<MessageMarkdown text={text} announce={() => undefined} onOpenPath={() => undefined} />);
    expect(local.match(/class="markdown-local-path"/g)).toHaveLength(3);
    expect(local).toContain('class="markdown-image-placeholder markdown-local-path"');
    expect(local).toContain("<code>src/a.ts:3</code></button>");
    expect(local).toContain('href="https://example.test"');
    expect(local).not.toContain("vk-local-path");
    expect(local).not.toContain("javascript:");
    expect(local).toContain("<pre><code>/Users/a/in-code.png");
    const plain = renderToStaticMarkup(<MessageMarkdown text={text} announce={() => undefined} />);
    expect(plain).not.toContain("<button type=\"button\" class=\"markdown");
    expect(plain).toContain("<span>笔记</span>");
  });
});
