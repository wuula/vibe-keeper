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
type Socket = Pick<WebSocket, "send" | "close"> & { readonly bufferedAmount?: number; onopen: ((event: Event) => void) | null; onmessage: ((event: MessageEvent) => void) | null; onclose: ((event: CloseEvent) => void) | null; onerror: ((event: Event) => void) | null };

/** One established session. A replaced link must never touch its successor. */
type Link = { socket: Socket; cipher: SessionCipher; sendChain: Promise<unknown>; lastFrame: number; timer?: ReturnType<typeof setTimeout> };

/**
 * ADR0576 limits in ms. Phones often lose a connection without any close event (Wi-Fi/cellular
 * switch, background suspension), so silence is checked with a harmless read instead.
 */
export const RELAY_TIMING = { connect: 15_000, silence: 10_000, probe: 10_000, resume: 5_000 };

const aborted = (signal: AbortSignal): unknown => signal.reason ?? new DOMException("Aborted", "AbortError");

/** Settles with `work`, or rejects as soon as the caller gives up. */
function abortable<T>(work: Promise<T>, signal?: AbortSignal): Promise<T> {
  if (!signal) return work;
  return new Promise<T>((resolve, reject) => {
    const cancel = () => reject(aborted(signal));
    if (signal.aborted) cancel();
    signal.addEventListener("abort", cancel, { once: true });
    work.then(resolve, reject).finally(() => signal.removeEventListener("abort", cancel));
  });
}

/** Multiplexes sealed `/v1/*` requests over one WebSocket; reconnects lazily after a close. */
export class RelayTransport {
  private connection: Promise<Link> | null = null;
  /** The socket being opened or in use; events of any other socket are ignored. */
  private active: Socket | null = null;
  private link: Link | null = null;
  private pending = new Map<number, Pending>();
  private nextId = 1;

  constructor(
    private pinned: Bytes,
    private store: RelayStore,
    private url = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/v1/relay/client`,
    private open: (url: string) => Socket = (url) => new WebSocket(url) as Socket,
    private timing = RELAY_TIMING,
  ) {}

  async request(method: "GET" | "POST", path: string, body?: string, contentType?: string, signal?: AbortSignal): Promise<RelayResponse> {
    if (signal?.aborted) throw aborted(signal);
    const link = await abortable(this.connect(), signal);
    const token = await this.store.token();
    // The caller may have given up, or the session may have ended, while the token was loading.
    if (signal?.aborted) throw aborted(signal);
    if (this.link !== link) throw new RelayError("relay_closed");
    const id = this.nextId++;
    const message = { t: "req", id, m: method, p: path, ...(contentType ? { ct: contentType } : {}), ...(token ? { tk: token } : {}), ...(body !== undefined ? { b: body } : {}) };
    const response = new Promise<RelayResponse>((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      signal?.addEventListener("abort", () => { if (this.pending.delete(id)) reject(aborted(signal)); }, { once: true });
    });
    this.send(link, message);
    if (link.timer === undefined) this.watch(link);
    return response;
  }

  /** Call when the page returns to the foreground or the network is back. */
  checkAlive(): void {
    if (this.link) this.probe(this.link, this.pending.size ? this.timing.probe : this.timing.resume);
  }

  close(): void {
    if (this.active) this.fail(this.active, new RelayError("relay_closed"));
  }

  private send(link: Link, message: object): void {
    // Sealing is asynchronous: chain it so frames leave in counter order.
    link.sendChain = link.sendChain.then(async () => {
      const sealed = await link.cipher.seal(encoder.encode(JSON.stringify(message)));
      link.socket.send(JSON.stringify({ t: "m", d: b64uEncode(sealed) }));
    }).catch((reason) => this.fail(link.socket, reason));
  }

  /** While answers are outstanding, probes a link that has been silent for too long. */
  private watch(link: Link): void {
    const since = Date.now();
    link.timer = setTimeout(() => {
      link.timer = undefined;
      if (this.link !== link || !this.pending.size) return;
      if (link.lastFrame >= since) this.watch(link);
      else this.probe(link, this.timing.probe);
    }, this.timing.silence);
  }

  /** Any frame within `limit` proves the link; otherwise it is dropped so the next request redials. */
  private probe(link: Link, limit: number): void {
    clearTimeout(link.timer);
    const since = Date.now();
    let answered = false;
    let buffered = Infinity;
    const id = this.nextId++;
    // Neither outcome concerns a caller: the probe only has to produce a frame.
    this.pending.set(id, { resolve: () => { answered = true; }, reject: () => undefined });
    this.send(link, { t: "req", id, m: "GET", p: "/v1/status" });
    const expire = () => {
      link.timer = undefined;
      if (this.link !== link) return;
      const waiting = link.socket.bufferedAmount ?? 0;
      if (answered || link.lastFrame > since) {
        this.pending.delete(id);
        if (this.pending.size) this.watch(link);
      } else if (waiting > 0 && waiting < buffered) {
        // A large upload is still leaving the phone; the probe is queued behind it.
        buffered = waiting;
        link.timer = setTimeout(expire, limit);
      } else this.fail(link.socket, new RelayError("relay_closed"));
    };
    link.timer = setTimeout(expire, limit);
  }

  private fail(socket: Socket, reason: unknown): void {
    try { socket.close(); } catch { /* already closed */ }
    // A late event of a replaced socket must not end the current session.
    if (this.active !== socket) return;
    clearTimeout(this.link?.timer);
    const pending = [...this.pending.values()];
    this.pending.clear();
    this.active = null;
    this.link = null;
    this.connection = null;
    for (const { reject } of pending) reject(reason);
  }

  private connect(): Promise<Link> {
    if (this.connection) return this.connection;
    const connection = new Promise<Link>((resolve, reject) => {
      const socket = this.open(this.url);
      this.active = socket;
      let receiveChain: Promise<unknown> = Promise.resolve();
      let keys: CryptoKeyPair | undefined;
      let phonePublic: Bytes | undefined;
      let cipher: SessionCipher | undefined;
      let link: Link | undefined;
      const settleFailure = (reason: unknown) => {
        clearTimeout(deadline);
        // No effect once the session is established.
        reject(reason);
        this.fail(socket, reason);
      };
      // Covers opening and the handshake: the relay may accept the phone while the computer is gone.
      const deadline = setTimeout(() => settleFailure(new RelayError("relay_closed")), this.timing.connect);
      socket.onopen = () => {
        void (async () => {
          keys = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
          phonePublic = new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey));
          socket.send(JSON.stringify({ t: "hello", v: 1, e: b64uEncode(phonePublic), k: b64uEncode(await relayKeyId(this.pinned)) }));
        })().catch(settleFailure);
      };
      socket.onmessage = (event) => {
        if (link) link.lastFrame = Date.now();
        // Opening is asynchronous: chain it so frames are opened in counter order.
        receiveChain = receiveChain.then(async () => {
          if (this.active !== socket) return;
          if (typeof event.data !== "string" || event.data.length > MAX_FRAME) throw new RelayError("relay_closed");
          const frame = JSON.parse(event.data) as { t?: string; e?: string; d?: string; code?: string };
          if (frame.t === "error") throw new RelayError(typeof frame.code === "string" ? frame.code : "relay_closed");
          if (frame.t === "welcome" && !cipher && keys && phonePublic && typeof frame.e === "string") {
            cipher = await phoneSession(keys, phonePublic, b64uDecode(frame.e), this.pinned);
            return;
          }
          if (frame.t !== "m" || !cipher || typeof frame.d !== "string") throw new RelayError("relay_closed");
          const message = JSON.parse(decoder.decode(await cipher.open(b64uDecode(frame.d)))) as { t?: string; id?: number; s?: number; ct?: string; b?: string; st?: string; h?: Record<string, string> };
          if (message.t === "ready" && !link) {
            if (this.active !== socket) return;
            clearTimeout(deadline);
            link = { socket, cipher, sendChain: Promise.resolve(), lastFrame: Date.now() };
            this.link = link;
            resolve(link);
            return;
          }
          if (message.t !== "res" || typeof message.id !== "number" || typeof message.s !== "number" || typeof message.b !== "string") throw new RelayError("relay_closed");
          if (typeof message.st === "string") await this.store.setToken(message.st || null);
          const pending = this.pending.get(message.id);
          this.pending.delete(message.id);
          pending?.resolve({ status: message.s, body: message.b, contentType: message.ct, headers: message.h && typeof message.h === "object" ? message.h : {} });
        }).catch(settleFailure);
      };
      // Queue behind frames still being opened so a refusal code (e.g. desktop_offline) wins.
      const closed = () => { receiveChain = receiveChain.then(() => settleFailure(new RelayError("relay_closed"))); };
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
