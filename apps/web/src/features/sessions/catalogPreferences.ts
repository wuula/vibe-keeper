export const CATALOG_PREFERENCES_KEY = "vibe-keeper.session-catalog.v1";
export type CatalogPreferences = { version: 1; names: Record<string, string>; groups: Record<string, string> };
export const emptyCatalogPreferences = (): CatalogPreferences => ({ version: 1, names: {}, groups: {} });
const MAX_BYTES = 256 * 1024;

function validMap(value: unknown, limit: number, name: boolean): value is Record<string, string> {
  return !!value && typeof value === "object" && !Array.isArray(value)
    && Object.keys(value).length <= limit
    && Object.entries(value).every(([key, text]) => key.length <= 8192 && typeof text === "string"
      && text.length <= (name ? 80 : 8192) && (!name || !!text.trim()) && !/[\u0000-\u001f\u007f]/.test(text));
}
export function loadCatalogPreferences(storage: Pick<Storage, "getItem">): CatalogPreferences {
  try {
    const raw = storage.getItem(CATALOG_PREFERENCES_KEY);
    if (!raw || new TextEncoder().encode(raw).length > MAX_BYTES) return emptyCatalogPreferences();
    const value = JSON.parse(raw);
    return value?.version === 1 && validMap(value.names, 512, true) && validMap(value.groups, 4096, false)
      ? value : emptyCatalogPreferences();
  } catch { return emptyCatalogPreferences(); }
}
export function saveCatalogPreferences(storage: Pick<Storage, "setItem">, value: CatalogPreferences): boolean {
  try {
    const raw = JSON.stringify(value);
    if (!validMap(value.names, 512, true) || !validMap(value.groups, 4096, false) || new TextEncoder().encode(raw).length > MAX_BYTES) return false;
    storage.setItem(CATALOG_PREFERENCES_KEY, raw);
    return true;
  } catch { return false; }
}
export const catalogGroupName = (path: string, preferences: CatalogPreferences) =>
  Object.hasOwn(preferences.names, path) ? preferences.names[path] : path.split(/[\\/]/).filter(Boolean).at(-1) || path;
export const catalogGroupPath = (key: string, path: string, preferences: CatalogPreferences) =>
  Object.hasOwn(preferences.groups, key) ? preferences.groups[key] : path;
