import { describe, expect, it } from "vitest";
import { filterBranches } from "./BranchPopup";

describe("branch filter", () => {
  it("matches names case-insensitively and keeps order", () => {
    const list = [{ name: "main" }, { name: "feature/Login" }, { name: "fix/login-redirect" }].map(row => ({ ...row, oid: "x", time: 0, subject: "" }));
    expect(filterBranches(list, "LOGIN").map(row => row.name)).toEqual(["feature/Login", "fix/login-redirect"]);
    expect(filterBranches(list, "  ").map(row => row.name)).toEqual(["main", "feature/Login", "fix/login-redirect"]);
  });
});
