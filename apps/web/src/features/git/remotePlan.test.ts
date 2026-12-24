import { describe, expect, it } from "vitest";
import { defaultPush, parseProgress, splitUpstream } from "./remotePlan";
import type { GitStatus } from "./api";

const status = (head: GitStatus["head"], upstream?: string): GitStatus => ({ head, ...(upstream ? { upstream: { name: upstream, ahead: 1, behind: 0 } } : {}), entries: [], truncated: false, filter_uncertain: false });

describe("remote plans", () => {
  it("splits upstreams by the longest matching remote", () => {
    expect(splitUpstream("origin/feature/x", ["origin"])).toEqual({ remote: "origin", branch: "feature/x" });
    expect(splitUpstream("team/a/main", ["team", "team/a"])).toEqual({ remote: "team/a", branch: "main" });
    expect(splitUpstream("gone/main", ["origin"])).toBeNull();
  });

  it("pushes to the upstream or offers to set one", () => {
    const branch = { kind: "branch", name: "feature", oid: "a".repeat(40) } as const;
    expect(defaultPush(status(branch, "origin/feat-remote"), ["origin"])).toEqual({ remote: "origin", branch: "feature", remoteBranch: "feat-remote", setUpstream: false });
    expect(defaultPush(status(branch), ["fork", "origin"])).toEqual({ remote: "origin", branch: "feature", remoteBranch: "feature", setUpstream: true });
    expect(defaultPush(status(branch), [])).toBeNull();
    expect(defaultPush(status({ kind: "detached", oid: "a".repeat(40) }), ["origin"])).toBeNull();
  });

  it("recognises Git's transfer phases and their percentage", () => {
    expect(parseProgress("Receiving objects:  42% (42/100)")).toEqual({ phase: "Receiving objects", percent: 42 });
    expect(parseProgress("remote: Counting objects: 100% (7/7), done.")).toEqual({ phase: "Counting objects", percent: 100 });
    expect(parseProgress("Enumerating objects: 5, done.")).toEqual({ phase: "Enumerating objects", percent: null });
    expect(parseProgress("remote: pre-receive hook says hi")).toEqual({ phase: null, percent: null });
  });
});
