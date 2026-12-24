import { describe, expect, it } from "vitest";
import { CHECK_INTERVAL_MS, defaultReleasePreferences, parseReleasePreferences, releaseCheckDue } from "./releasePreferences";

describe("release check scheduling", () => {
  it("defaults on, bounds corrupt preferences and keeps explicit opt-out", () => {
    expect(parseReleasePreferences(null)).toEqual(defaultReleasePreferences);
    expect(parseReleasePreferences("bad JSON")).toEqual(defaultReleasePreferences);
    expect(parseReleasePreferences('{"autoCheck":false,"lastAttemptMs":-1,"ignoredVersion":10}')).toEqual({ ...defaultReleasePreferences, autoCheck: false });
    expect(parseReleasePreferences('{"autoCheck":false,"lastAttemptMs":120,"ignoredVersion":"0.2.0"}')).toEqual({ autoCheck: false, lastAttemptMs: 120, ignoredVersion: "0.2.0" });
  });
  it("throttles failed attempts too, handles clock reversal and honours disable", () => {
    const preferences = { ...defaultReleasePreferences, lastAttemptMs: 100 };
    expect(releaseCheckDue(preferences, 100 + CHECK_INTERVAL_MS - 1)).toBe(false);
    expect(releaseCheckDue(preferences, 100 + CHECK_INTERVAL_MS)).toBe(true);
    expect(releaseCheckDue(preferences, 50)).toBe(true);
    expect(releaseCheckDue({ ...preferences, autoCheck: false }, 100 + CHECK_INTERVAL_MS)).toBe(false);
  });
});
