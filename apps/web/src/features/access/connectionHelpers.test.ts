import { describe, expect, it } from "vitest";
import { remotePageAddress, tailscalePageAddress } from "./connectionAddress";
import { localConnectionChecks } from "./ConnectionDiagnostics";
import { browserPreview } from "../../lib/model";

describe("connection helpers", () => {
  it("copies a phone page address without changing the origin or including pairing material", () => {
    const address = remotePageAddress("http://192.168.1.20:42831");
    expect(address).toBe("http://192.168.1.20:42831/remote");
    expect(remotePageAddress("https://desktop.tail-test.ts.net")).toBe("https://desktop.tail-test.ts.net/remote");
    expect(remotePageAddress(address)).toBe(address);
    for (const url of ["http://host/?token=secret", "http://user:secret@host", "http://host/#pair", "javascript:1", "http://host/v1/pair"]) expect(remotePageAddress(url)).toBeNull();
  });
  it("does not treat stale URLs or a proxy configuration as verified phone connectivity", () => {
    const snapshot = browserPreview();
    snapshot.connection = "disconnected";
    snapshot.remoteLanUrl = "http://192.168.1.20:42831";
    snapshot.remoteExternalUpstream = "http://127.0.0.1:42831";
    const rows = localConnectionChecks(snapshot);
    expect(rows[1].state).toBe("warning");
    expect(rows.at(-1)?.state).toBe("warning");
    // ADR0385: the last check always explains network-environment causes.
    expect(rows.at(-1)?.label).toBe("网络环境");
    expect(rows.at(-1)?.detail).toContain("可能是网络环境原因");
  });
  it("only exposes a live Tailscale URL matching the explicitly selected transport", () => {
    const snapshot = browserPreview();
    snapshot.connection = "connected";
    snapshot.remoteEnabled = true;
    snapshot.remoteTailscaleEnabled = true;
    snapshot.remoteTailscaleMode = "http";
    snapshot.remoteTailscaleStatus = { state: "ready", message: "ready" };
    snapshot.remoteTailscaleUrl = "http://100.64.1.2:42836";
    expect(tailscalePageAddress(snapshot)).toBe("http://100.64.1.2:42836/remote");
    snapshot.remoteTailscaleMode = "https";
    expect(tailscalePageAddress(snapshot)).toBeNull();
    expect(localConnectionChecks(snapshot)[2].state).toBe("warning");
    snapshot.remoteTailscaleUrl = "https://desktop.tail-test.ts.net";
    expect(tailscalePageAddress(snapshot)).toBe("https://desktop.tail-test.ts.net/remote");
    snapshot.remoteTailscaleStatus.state = "authorization_required";
    expect(tailscalePageAddress(snapshot)).toBeNull();
    snapshot.remoteTailscaleStatus = undefined;
    snapshot.remoteTailscaleMode = undefined;
    snapshot.remoteTailscaleHttps = { state: "ready", message: "legacy HTTPS" };
    expect(tailscalePageAddress(snapshot)).toBe("https://desktop.tail-test.ts.net/remote");
    snapshot.remoteTailscaleEnabled = false;
    expect(tailscalePageAddress(snapshot)).toBeNull();
  });
});
