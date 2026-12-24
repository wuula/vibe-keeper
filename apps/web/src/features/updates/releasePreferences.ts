export const RELEASE_CHECK_KEY = "vibe-keeper.release-check.v1";
export const CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;

export type ReleasePreferences = { autoCheck: boolean; lastAttemptMs: number; ignoredVersion: string | null };
export const defaultReleasePreferences: ReleasePreferences = { autoCheck: true, lastAttemptMs: 0, ignoredVersion: null };

export function parseReleasePreferences(raw: string | null): ReleasePreferences {
  try {
    const value: unknown = JSON.parse(raw ?? "null");
    if (!value || typeof value !== "object") return { ...defaultReleasePreferences };
    const settings = value as Record<string, unknown>;
    return {
      autoCheck: typeof settings.autoCheck === "boolean" ? settings.autoCheck : true,
      lastAttemptMs: typeof settings.lastAttemptMs === "number" && Number.isSafeInteger(settings.lastAttemptMs) && settings.lastAttemptMs >= 0 ? settings.lastAttemptMs : 0,
      ignoredVersion: typeof settings.ignoredVersion === "string" && settings.ignoredVersion.length <= 128 ? settings.ignoredVersion : null,
    };
  } catch { return { ...defaultReleasePreferences }; }
}

export function releaseCheckDue(settings: ReleasePreferences, now: number): boolean {
  return settings.autoCheck && (settings.lastAttemptMs === 0 || now < settings.lastAttemptMs || now - settings.lastAttemptMs >= CHECK_INTERVAL_MS);
}
