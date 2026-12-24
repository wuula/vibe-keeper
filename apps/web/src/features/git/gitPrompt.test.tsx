import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { beginGitNetwork, gitNetworkActive, promptKind } from "./gitPrompt";
import { GitPromptForm } from "./PromptDialog";

describe("git prompts", () => {
  it("tracks running network operations per repository", () => {
    const first = beginGitNetwork("a");
    const second = beginGitNetwork("a");
    expect(gitNetworkActive("a")).toBe(true);
    expect(gitNetworkActive("b")).toBe(false);
    first();
    first();
    expect(gitNetworkActive("a")).toBe(true);
    second();
    expect(gitNetworkActive("a")).toBe(false);
    expect(gitNetworkActive(null)).toBe(false);
  });

  it("confirms host keys and hides secrets", () => {
    expect(promptKind("Are you sure you want to continue connecting (yes/no/[fingerprint])?", false)).toBe("confirm");
    expect(promptKind("Password for 'https://u@example.com': ", true)).toBe("secret");
    expect(promptKind("Username for 'https://example.com': ", false)).toBe("text");
    const secret = renderToStaticMarkup(<GitPromptForm prompt={{ id: "1", text: "Password:", secret: true }} onAnswer={() => {}} />);
    expect(secret).toContain('type="password"');
    expect(secret).toContain('autoComplete="off"');
    const confirm = renderToStaticMarkup(<GitPromptForm prompt={{ id: "2", text: "Continue (yes/no)?", secret: false }} onAnswer={() => {}} />);
    expect(confirm).not.toContain("<input");
  });
});
