import type { AppSnapshot } from "../../lib/model";

export function tailscaleAccessStatus(snapshot: AppSnapshot) {
  return snapshot.remoteTailscaleStatus ?? (snapshot.remoteTailscaleMode === "http" ? undefined : snapshot.remoteTailscaleHttps);
}

export function tailscalePageAddress(snapshot: AppSnapshot): string | null {
  const mode = snapshot.remoteTailscaleMode ?? "https";
  if (snapshot.connection !== "connected" || !snapshot.remoteEnabled || !snapshot.remoteTailscaleEnabled || tailscaleAccessStatus(snapshot)?.state !== "ready") return null;
  const address = remotePageAddress(snapshot.remoteTailscaleUrl);
  return address?.startsWith(`${mode}://`) ? address : null;
}

export function remotePageAddress(value?: string | null): string | null {
  if (!value || value.length > 512) return null;
  try {
    const url = new URL(value);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash || !["/", "/remote"].includes(url.pathname)) return null;
    return `${url.origin}/remote`;
  } catch { return null; }
}
