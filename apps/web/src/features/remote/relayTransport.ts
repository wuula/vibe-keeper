/**
 * ADR0385 `vk-relay-1` in the browser: the phone side of the end-to-end encrypted relay.
 *
 * The page pins the computer's static P-256 key from the copied address (`#vk1.<key>`). Each
 * WebSocket runs one handshake (ephemeral ECDH with the computer's ephemeral and static keys,
 * HKDF-SHA256, two AES-256-GCM keys with implicit counters). Every `/v1/*` request then travels
 * sealed; the relay in the user's Cloudflare account only forwards ciphertext. Frame formats and
 * the fixed vector are specified in crates/remote/src/relay.
 */

/** Typed arrays backed by a plain ArrayBuffer, as WebCrypto requires. */
type Bytes = Uint8Array<ArrayBuffer>;
const PROTOCOL = "vk-relay-1";
const encoder = new TextEncoder();
const decoder = new TextDecoder();
/** 65-byte uncompressed P-256 key, base64url without padding. */
export const RELAY_FRAGMENT = /^#vk1\.([A-Za-z0-9_-]{87})$/;
const MAX_FRAME = 8 * 1024 * 1024;

export function b64uEncode(bytes: Bytes): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function b64uDecode(text: string): Bytes {
  const padded = text.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (text.length % 4)) % 4);
  const binary = atob(padded);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

const concat = (...parts: Bytes[]): Bytes => {
  const output = new Uint8Array(parts.reduce((total, part) => total + part.length, 0));
  let offset = 0;
  for (const part of parts) { output.set(part, offset); offset += part.length; }
  return output;
};

export async function relayKeyId(desktopStatic: Bytes): Promise<Bytes> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", desktopStatic)).slice(0, 16);
}

const ecdhPublic = (raw: Bytes) => crypto.subtle.importKey("raw", raw, { name: "ECDH", namedCurve: "P-256" }, false, []);

/** Direction-separated AES-256-GCM with implicit counters; callers must serialize each direction. */
export class SessionCipher {
  private sendCounter = 0n;
  private receiveCounter = 0n;
  constructor(private sendKey: CryptoKey, private sendAad: Bytes, private receiveKey: CryptoKey, private receiveAad: Bytes) {}

  private static nonce(counter: bigint): Bytes {
    const nonce = new Uint8Array(12);
    new DataView(nonce.buffer).setBigUint64(4, counter);
    return nonce;
  }

  async seal(plaintext: Bytes): Promise<Bytes> {
    const iv = SessionCipher.nonce(this.sendCounter++);
    return new Uint8Array(await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: this.sendAad }, this.sendKey, plaintext));
  }

  async open(ciphertext: Bytes): Promise<Bytes> {
    const plaintext = await crypto.subtle.decrypt({ name: "AES-GCM", iv: SessionCipher.nonce(this.receiveCounter), additionalData: this.receiveAad }, this.receiveKey, ciphertext);
    this.receiveCounter++;
    return new Uint8Array(plaintext);
  }
}

/** Phone side key derivation, identical to `crypto::PhoneHandshake::finish` in Rust. */
export async function phoneSession(phone: CryptoKeyPair, phonePublic: Bytes, desktopEphemeral: Bytes, desktopStatic: Bytes): Promise<SessionCipher> {
  const derive = async (raw: Bytes) => new Uint8Array(await crypto.subtle.deriveBits({ name: "ECDH", public: await ecdhPublic(raw) }, phone.privateKey, 256));
  const ikm = concat(await derive(desktopEphemeral), await derive(desktopStatic));
  const salt = new Uint8Array(await crypto.subtle.digest("SHA-256", concat(encoder.encode(PROTOCOL), phonePublic, desktopEphemeral, desktopStatic)));
  const material = await crypto.subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
  const okm = new Uint8Array(await crypto.subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt, info: encoder.encode(`${PROTOCOL} keys`) }, material, 512));
  const aes = (bytes: Bytes, usage: KeyUsage) => crypto.subtle.importKey("raw", bytes, "AES-GCM", false, [usage]);
  return new SessionCipher(await aes(okm.slice(0, 32), "encrypt"), encoder.encode(`${PROTOCOL} p2d`), await aes(okm.slice(32), "decrypt"), encoder.encode(`${PROTOCOL} d2p`));
}

/** Pinned computer key and device token for this relay origin. */
export interface RelayStore {
  pin(): Promise<Bytes | null>;
  setPin(key: Bytes): Promise<void>;
  token(): Promise<string | null>;
  setToken(token: string | null): Promise<void>;
}

export class MemoryRelayStore implements RelayStore {
  constructor(private pinned: Bytes | null = null, private device: string | null = null) {}
  async pin() { return this.pinned; }
  async setPin(key: Bytes) { this.pinned = key; }
  async token() { return this.device; }
  async setToken(token: string | null) { this.device = token; }
}

/** IndexedDB scoped to the relay origin (ADR0385); the token is never a Cookie in relay mode. */
export class IndexedDbRelayStore implements RelayStore {
  private database(): Promise<IDBDatabase> {
    return new Promise((resolve, reject) => {
      const request = indexedDB.open("vibe-relay-v1", 1);
      request.onupgradeneeded = () => request.result.createObjectStore("kv");
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
      request.onblocked = () => reject(new Error("Relay storage blocked"));
    });
  }
  private async access<T>(mode: IDBTransactionMode, work: (store: IDBObjectStore) => IDBRequest<T>): Promise<T> {
    const db = await this.database();
    try {
      return await new Promise<T>((resolve, reject) => {
        const transaction = db.transaction("kv", mode);
        const request = work(transaction.objectStore("kv"));
        transaction.oncomplete = () => resolve(request.result);
        transaction.onabort = transaction.onerror = () => reject(transaction.error);
      });
    } finally { db.close(); }
  }
  async pin() {
    const value = await this.access("readonly", (store) => store.get("pin") as IDBRequest<string | undefined>);
    return typeof value === "string" ? b64uDecode(value) : null;
  }
  async setPin(key: Bytes) { await this.access("readwrite", (store) => store.put(b64uEncode(key), "pin")); }
  async token() {
    const value = await this.access("readonly", (store) => store.get("token") as IDBRequest<string | undefined>);
    return typeof value === "string" && value ? value : null;
  }
  async setToken(token: string | null) {
    if (token) await this.access("readwrite", (store) => store.put(token, "token"));
    else await this.access("readwrite", (store) => store.delete("token"));
  }
}

/** `desktop_offline`, `identity_mismatch`, `relay_busy`, `unsupported_protocol` or `relay_closed`. */
export class RelayError extends Error {
  constructor(public code: string) { super(code); }
}

export type RelayResponse = { status: number; body: string; contentType?: string; headers: Record<string, string> };
type Pending = { resolve: (response: RelayResponse) => void; reject: (reason: unknown) => void };
type Socket = Pick<WebSocket, "send" | "close"> & { onopen: ((event: Event) => void) | null; onmessage: ((event: MessageEvent) => void) | null; onclose: ((event: CloseEvent) => void) | null; onerror: ((event: Event) => void) | null };

/** Multiplexes sealed `/v1/*` requests over one WebSocket; reconnects lazily after a close. */
export class RelayTransport {
  private connection: Promise<{ socket: Socket; cipher: SessionCipher }> | null = null;
  private pending = new Map<number, Pending>();
  private nextId = 1;
  private sendChain: Promise<unknown> = Promise.resolve();
  private receiveChain: Promise<unknown> = Promise.resolve();

  constructor(
    private pinned: Bytes,
    private store: RelayStore,
    private url = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/v1/relay/client`,
    private open: (url: string) => Socket = (url) => new WebSocket(url) as Socket,
  ) {}

  async request(method: "GET" | "POST", path: string, body?: string, contentType?: string, signal?: AbortSignal): Promise<RelayResponse> {
    if (signal?.aborted) throw signal.reason ?? new DOMException("Aborted", "AbortError");
    const { socket, cipher } = await this.connect();
    const token = await this.store.token();
    // The caller may have given up while the session or token was loading.
    if (signal?.aborted) throw signal.reason ?? new DOMException("Aborted", "AbortError");
    const id = this.nextId++;
    const message = { t: "req", id, m: method, p: path, ...(contentType ? { ct: contentType } : {}), ...(token ? { tk: token } : {}), ...(body !== undefined ? { b: body } : {}) };
    const response = new Promise<RelayResponse>((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      signal?.addEventListener("abort", () => { if (this.pending.delete(id)) reject(signal.reason ?? new DOMException("Aborted", "AbortError")); }, { once: true });
    });
    // Sealing is asynchronous: chain it so frames leave in counter order.
    this.sendChain = this.sendChain.then(async () => {
      const sealed = await cipher.seal(encoder.encode(JSON.stringify(message)));
      socket.send(JSON.stringify({ t: "m", d: b64uEncode(sealed) }));
    }).catch((reason) => this.fail(socket, reason));
    return response;
  }

  close(): void {
    void this.connection?.then(({ socket }) => socket.close(), () => undefined);
    this.connection = null;
  }

  private fail(socket: Socket, reason: unknown): void {
    for (const pending of this.pending.values()) pending.reject(reason);
    this.pending.clear();
    this.connection = null;
    try { socket.close(); } catch { /* already closed */ }
  }

  private connect(): Promise<{ socket: Socket; cipher: SessionCipher }> {
    if (this.connection) return this.connection;
    this.sendChain = Promise.resolve();
    this.receiveChain = Promise.resolve();
    const connection = new Promise<{ socket: Socket; cipher: SessionCipher }>((resolve, reject) => {
      const socket = this.open(this.url);
      let keys: CryptoKeyPair | undefined;
      let phonePublic: Bytes | undefined;
      let cipher: SessionCipher | undefined;
      let established = false;
      const settleFailure = (reason: unknown) => {
        if (!established) reject(reason);
        this.fail(socket, reason);
      };
      socket.onopen = () => {
        void (async () => {
          keys = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
          phonePublic = new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey));
          socket.send(JSON.stringify({ t: "hello", v: 1, e: b64uEncode(phonePublic), k: b64uEncode(await relayKeyId(this.pinned)) }));
        })().catch(settleFailure);
      };
      socket.onmessage = (event) => {
        // Opening is asynchronous: chain it so frames are opened in counter order.
        this.receiveChain = this.receiveChain.then(async () => {
          if (typeof event.data !== "string" || event.data.length > MAX_FRAME) throw new RelayError("relay_closed");
          const frame = JSON.parse(event.data) as { t?: string; e?: string; d?: string; code?: string };
          if (frame.t === "error") throw new RelayError(typeof frame.code === "string" ? frame.code : "relay_closed");
          if (frame.t === "welcome" && !cipher && keys && phonePublic && typeof frame.e === "string") {
            cipher = await phoneSession(keys, phonePublic, b64uDecode(frame.e), this.pinned);
            return;
          }
          if (frame.t !== "m" || !cipher || typeof frame.d !== "string") throw new RelayError("relay_closed");
          const message = JSON.parse(decoder.decode(await cipher.open(b64uDecode(frame.d)))) as { t?: string; id?: number; s?: number; ct?: string; b?: string; st?: string; h?: Record<string, string> };
          if (message.t === "ready" && !established) { established = true; resolve({ socket, cipher }); return; }
          if (message.t !== "res" || typeof message.id !== "number" || typeof message.s !== "number" || typeof message.b !== "string") throw new RelayError("relay_closed");
          if (typeof message.st === "string") await this.store.setToken(message.st || null);
          const pending = this.pending.get(message.id);
          this.pending.delete(message.id);
          pending?.resolve({ status: message.s, body: message.b, contentType: message.ct, headers: message.h && typeof message.h === "object" ? message.h : {} });
        }).catch(settleFailure);
      };
      // Queue behind frames still being opened so a refusal code (e.g. desktop_offline) wins.
      const closed = () => { this.receiveChain = this.receiveChain.then(() => settleFailure(new RelayError("relay_closed"))); };
      socket.onerror = closed;
      socket.onclose = closed;
    });
    this.connection = connection;
    connection.catch(() => { if (this.connection === connection) this.connection = null; });
    return connection;
  }
}

/**
 * Chooses relay mode for this page: a `#vk1.<key>` address pins (or replaces) the computer key;
 * otherwise a previously pinned key keeps relay mode. Returns null for non-relay entries.
 */
export async function prepareRelay(store: RelayStore = new IndexedDbRelayStore()): Promise<RelayTransport | null> {
  const match = RELAY_FRAGMENT.exec(location.hash);
  if (match) {
    const key = b64uDecode(match[1]);
    const previous = await store.pin();
    if (!previous || b64uEncode(previous) !== match[1]) {
      // A different computer identity invalidates the old device token.
      await store.setToken(null);
      await store.setPin(key);
    }
    history.replaceState(null, "", `${location.pathname}${location.search}`);
    return new RelayTransport(key, store);
  }
  const pinned = await store.pin();
  return pinned ? new RelayTransport(pinned, store) : null;
}

/** A relay origin answers its phone WebSocket path over plain HTTP with 426. */
export async function isRelayOrigin(): Promise<boolean> {
  try { return (await fetch("/v1/relay/client", { cache: "no-store" })).status === 426; } catch { return false; }
}
