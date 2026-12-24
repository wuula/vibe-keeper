import { createECDH } from "node:crypto";
import { describe, expect, it } from "vitest";
import { MemoryRelayStore, RelayError, RelayTransport, SessionCipher, b64uDecode, b64uEncode, phoneSession, relayKeyId } from "./relayTransport";

const hex = (bytes: Uint8Array) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
const fromHex = (text: string) => new Uint8Array(text.match(/../g)!.map((pair) => parseInt(pair, 16)));
const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** P-256 key pair for a small fixed scalar, as used by the Rust fixed vector. */
async function fixedPair(scalar: number): Promise<{ pair: CryptoKeyPair; raw: Uint8Array<ArrayBuffer> }> {
  const d = Buffer.alloc(32); d[31] = scalar;
  const ecdh = createECDH("prime256v1"); ecdh.setPrivateKey(d);
  const raw = new Uint8Array(ecdh.getPublicKey());
  const jwk = { kty: "EC", crv: "P-256", d: b64uEncode(new Uint8Array(d)), x: b64uEncode(raw.slice(1, 33)), y: b64uEncode(raw.slice(33)), ext: true };
  const privateKey = await crypto.subtle.importKey("jwk", jwk, { name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
  const publicKey = await crypto.subtle.importKey("raw", raw, { name: "ECDH", namedCurve: "P-256" }, true, []);
  return { pair: { privateKey, publicKey }, raw };
}

describe("vk-relay-1 browser cryptography", () => {
  it("matches the Rust fixed vector byte for byte (scalars 1/2/3)", async () => {
    const desktopStatic = await fixedPair(1), phone = await fixedPair(2), desktopEphemeral = await fixedPair(3);
    expect(hex(await relayKeyId(desktopStatic.raw))).toBe("698bea63dc44a344663ff1429aea1084");
    const cipher = await phoneSession(phone.pair, phone.raw, desktopEphemeral.raw, desktopStatic.raw);
    expect(decoder.decode(await cipher.open(fromHex("ced3604d2783e9b3add05bc935391819d07dba45f302fb13f6f1d785ef")))).toBe('{"t":"ready"}');
    expect(hex(await cipher.seal(encoder.encode("hello")))).toBe("9307b85a1f86ca9944b8e1dbf054db702d357153b4");
  });

  it("round-trips base64url without padding", () => {
    const bytes = new Uint8Array([0, 255, 62, 63, 250]);
    expect(b64uEncode(bytes)).not.toMatch(/[+/=]/);
    expect(Array.from(b64uDecode(b64uEncode(bytes)))).toEqual(Array.from(bytes));
  });
});

/** A computer that speaks vk-relay-1 through an in-memory socket (the relay is transparent). */
async function fakeDesktop(options: { refuse?: string; muteHandshake?: boolean } = {}) {
  const identity = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
  const identityRaw = new Uint8Array(await crypto.subtle.exportKey("raw", identity.publicKey));
  const requests: Array<Record<string, unknown>> = [];
  let tokenIssued = false;
  const sockets: Array<{ muted: boolean; bufferedAmount: number; onclose: ((event: CloseEvent) => void) | null; closed: boolean }> = [];
  const open = () => {
    let cipher: SessionCipher | undefined;
    let chain: Promise<unknown> = Promise.resolve();
    const socket = {
      onopen: null as ((event: Event) => void) | null,
      onmessage: null as ((event: MessageEvent) => void) | null,
      onclose: null as ((event: CloseEvent) => void) | null,
      onerror: null as ((event: Event) => void) | null,
      closed: false,
      /** Half-open: frames vanish in both directions and no close event arrives. */
      muted: false,
      bufferedAmount: 0,
      reply(frame: object) { queueMicrotask(() => socket.onmessage?.({ data: JSON.stringify(frame) } as MessageEvent)); },
      close() { if (!socket.closed) { socket.closed = true; queueMicrotask(() => socket.onclose?.({} as CloseEvent)); } },
      send(data: string) {
        if (socket.muted || options.muteHandshake) return;
        chain = chain.then(async () => {
          const frame = JSON.parse(data);
          if (frame.t === "hello") {
            if (options.refuse) { socket.reply({ t: "error", code: options.refuse }); socket.close(); return; }
            expect(frame.k).toBe(b64uEncode(await relayKeyId(identityRaw)));
            const ephemeral = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
            const ephemeralRaw = new Uint8Array(await crypto.subtle.exportKey("raw", ephemeral.publicKey));
            const phoneRaw = b64uDecode(frame.e);
            const pub = await crypto.subtle.importKey("raw", phoneRaw, { name: "ECDH", namedCurve: "P-256" }, false, []);
            const dh = async (key: CryptoKey) => new Uint8Array(await crypto.subtle.deriveBits({ name: "ECDH", public: pub }, key, 256));
            const ikm = new Uint8Array([...await dh(ephemeral.privateKey), ...await dh(identity.privateKey)]);
            const salt = new Uint8Array(await crypto.subtle.digest("SHA-256", new Uint8Array([...encoder.encode("vk-relay-1"), ...phoneRaw, ...ephemeralRaw, ...identityRaw])));
            const material = await crypto.subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
            const okm = new Uint8Array(await crypto.subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt, info: encoder.encode("vk-relay-1 keys") }, material, 512));
            const aes = (bytes: Uint8Array<ArrayBuffer>, usage: KeyUsage) => crypto.subtle.importKey("raw", bytes, "AES-GCM", false, [usage]);
            cipher = new SessionCipher(await aes(okm.slice(32), "encrypt"), encoder.encode("vk-relay-1 d2p"), await aes(okm.slice(0, 32), "decrypt"), encoder.encode("vk-relay-1 p2d"));
            socket.reply({ t: "welcome", e: b64uEncode(ephemeralRaw) });
            socket.reply({ t: "m", d: b64uEncode(await cipher.seal(encoder.encode('{"t":"ready"}'))) });
            return;
          }
          const request = JSON.parse(decoder.decode(await cipher!.open(b64uDecode(frame.d))));
          requests.push(request);
          const response = request.p === "/v1/pair"
            ? (tokenIssued = true, { t: "res", id: request.id, s: 200, ct: "application/json", b: '{"device_id":"d"}', st: "device-token" })
            : request.p === "/v1/slow"
              ? null
              : { t: "res", id: request.id, s: request.tk === "device-token" ? 200 : 401, ct: "application/json", b: '{"ok":true}', h: { "x-vibe-device-scope": "scope-1" } };
          if (response) socket.reply({ t: "m", d: b64uEncode(await cipher!.seal(encoder.encode(JSON.stringify(response)))) });
        });
      },
    };
    sockets.push(socket);
    queueMicrotask(() => socket.onopen?.({} as Event));
    return socket;
  };
  return { identityRaw, requests, open, sockets, options, tokenIssued: () => tokenIssued };
}

describe("RelayTransport", () => {
  it("pairs, stores the device token and sends it on later sealed requests", async () => {
    const desktop = await fakeDesktop();
    const store = new MemoryRelayStore(desktop.identityRaw);
    const transport = new RelayTransport(desktop.identityRaw, store, "wss://relay.test/v1/relay/client", desktop.open);
    const unpaired = await transport.request("GET", "/v1/sessions");
    expect(unpaired.status).toBe(401);
    const [paired, parallel] = await Promise.all([
      transport.request("POST", "/v1/pair", '{"code":"12345678"}', "application/json"),
      transport.request("GET", "/v1/status"),
    ]);
    expect(paired.status).toBe(200);
    expect(parallel.headers["x-vibe-device-scope"]).toBe("scope-1");
    expect(await store.token()).toBe("device-token");
    const authenticated = await transport.request("GET", "/v1/sessions");
    expect(authenticated.status).toBe(200);
    expect(desktop.requests.at(-1)).toMatchObject({ t: "req", m: "GET", p: "/v1/sessions", tk: "device-token" });
    expect(desktop.requests.find((request) => request.p === "/v1/pair")).toMatchObject({ ct: "application/json", b: '{"code":"12345678"}' });
  });

  it("aborts a pending request without breaking the session", async () => {
    const desktop = await fakeDesktop();
    const transport = new RelayTransport(desktop.identityRaw, new MemoryRelayStore(), "wss://relay.test/v1/relay/client", desktop.open);
    const controller = new AbortController();
    const slow = transport.request("GET", "/v1/slow", undefined, undefined, controller.signal);
    controller.abort();
    await expect(slow).rejects.toBeTruthy();
    expect((await transport.request("GET", "/v1/status")).status).toBe(401);
  });

  it("surfaces relay refusals such as an offline computer or a reset identity", async () => {
    for (const code of ["desktop_offline", "identity_mismatch"]) {
      const desktop = await fakeDesktop({ refuse: code });
      const transport = new RelayTransport(desktop.identityRaw, new MemoryRelayStore(), "wss://relay.test/v1/relay/client", desktop.open);
      const failure = await transport.request("GET", "/v1/status").catch((reason) => reason);
      expect(failure).toBeInstanceOf(RelayError);
      expect((failure as RelayError).code).toBe(code);
    }
  });

  describe("dead connections (ADR0576)", () => {
    const timing = { connect: 200, silence: 60, probe: 60, resume: 30 };
    const start = async (options: { muteHandshake?: boolean } = {}) => {
      const desktop = await fakeDesktop(options);
      return { desktop, transport: new RelayTransport(desktop.identityRaw, new MemoryRelayStore(), "wss://relay.test/v1/relay/client", desktop.open, timing) };
    };
    const code = (work: Promise<unknown>) => work.then(() => "resolved", (reason) => reason instanceof RelayError ? reason.code : reason);

    it("gives up a handshake the computer never answers, then dials again", async () => {
      const { desktop, transport } = await start({ muteHandshake: true });
      expect(await code(transport.request("GET", "/v1/status"))).toBe("relay_closed");
      desktop.options.muteHandshake = false;
      expect((await transport.request("GET", "/v1/status")).status).toBe(401);
      expect(desktop.sockets).toHaveLength(2);
    });

    it("lets a caller give up while the connection is still being made", async () => {
      const { transport } = await start({ muteHandshake: true });
      const controller = new AbortController();
      const waiting = transport.request("GET", "/v1/status", undefined, undefined, controller.signal);
      controller.abort(new Error("gave up"));
      await expect(waiting).rejects.toThrow("gave up");
    });

    it("replaces a silent connection without resending the unanswered request", async () => {
      const { desktop, transport } = await start();
      await transport.request("GET", "/v1/status");
      desktop.sockets[0].muted = true;
      expect(await code(transport.request("POST", "/v1/sessions/a/messages", "{}"))).toBe("relay_closed");
      expect(desktop.sockets[0].closed).toBe(true);
      expect((await transport.request("GET", "/v1/status")).status).toBe(401);
      expect(desktop.sockets).toHaveLength(2);
      expect(desktop.requests.some((request) => request.m === "POST")).toBe(false);
    });

    it("keeps a live connection while one answer is slow", async () => {
      const { desktop, transport } = await start();
      const controller = new AbortController();
      const slow = transport.request("GET", "/v1/slow", undefined, undefined, controller.signal);
      const outcome = code(slow);
      await new Promise((resolve) => setTimeout(resolve, 500));
      expect(desktop.sockets).toHaveLength(1);
      expect(desktop.sockets[0].closed).toBe(false);
      controller.abort("done");
      expect(await outcome).toBe("done");
    });

    it("checks the connection when the page returns to the foreground", async () => {
      const { desktop, transport } = await start();
      await transport.request("GET", "/v1/status");
      transport.checkAlive();
      await new Promise((resolve) => setTimeout(resolve, 100));
      expect(desktop.sockets[0].closed).toBe(false);
      desktop.sockets[0].muted = true;
      transport.checkAlive();
      await new Promise((resolve) => setTimeout(resolve, 100));
      expect(desktop.sockets[0].closed).toBe(true);
      expect((await transport.request("GET", "/v1/status")).status).toBe(401);
    });

    it("waits for an upload that is still leaving the phone", async () => {
      const { desktop, transport } = await start();
      await transport.request("GET", "/v1/status");
      const socket = desktop.sockets[0];
      socket.muted = true;
      socket.bufferedAmount = 1_000_000;
      const draining = setInterval(() => { socket.bufferedAmount = Math.max(1, socket.bufferedAmount - 50_000); }, 10);
      const outcome = code(transport.request("POST", "/v1/sessions/a/image-messages", "{}"));
      await new Promise((resolve) => setTimeout(resolve, 170));
      expect(socket.closed).toBe(false);
      clearInterval(draining);
      expect(await outcome).toBe("relay_closed");
    });

    it("ignores a late close of a replaced connection", async () => {
      const { desktop, transport } = await start();
      await transport.request("GET", "/v1/status");
      const late = desktop.sockets[0].onclose;
      transport.close();
      const controller = new AbortController();
      await transport.request("GET", "/v1/status");
      const slow = code(transport.request("GET", "/v1/slow", undefined, undefined, controller.signal));
      late?.({} as CloseEvent);
      expect((await transport.request("GET", "/v1/status")).status).toBe(401);
      expect(desktop.sockets).toHaveLength(2);
      controller.abort("done");
      expect(await slow).toBe("done");
    });
  });
});
