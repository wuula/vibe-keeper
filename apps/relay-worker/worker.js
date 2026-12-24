// Vibe Keeper relay (ADR0385, vk-relay-1). Deployed by the desktop app into the user's own
// Cloudflare account. It only forwards opaque frames between the user's computer and phones and
// serves the computer's public web build; it never decrypts, logs or stores messages.

const MAX_FRAME = 12 * 1024 * 1024;
const MAX_PHONES = 64;
const ASSET_TIMEOUT_MS = 10_000;
// ADR0520: content-hashed build files never change under their path; pages and APIs stay no-store.
const IMMUTABLE_ASSET_CACHE = "private, max-age=31536000, immutable";

/** Whether the phone's Accept-Encoding admits gzip (a q=0 weight refuses it). */
export function acceptsGzip(header) {
  if (typeof header !== "string") return false;
  return header.split(",").some((coding) => {
    const [name, ...parameters] = coding.split(";").map((part) => part.trim());
    const refused = parameters.some((parameter) => /^q=0(\.0*)?$/.test(parameter));
    return (name.toLowerCase() === "gzip" || name === "*") && !refused;
  });
}

function securityHeaders(host) {
  return {
    "Cache-Control": "no-store",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
    // `media-src blob:` lets the phone play a video it assembled from relay chunks (ADR0504).
    // `wss://host` is listed explicitly because some Safari versions do not match it with 'self'.
    "Content-Security-Policy": `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' blob:; connect-src 'self' wss://${host}; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'`,
  };
}

/** Constant-time comparison of the presented bearer token with the deployment secret. */
export function authorized(header, secret) {
  if (typeof header !== "string" || typeof secret !== "string" || secret.length < 32) return false;
  const expected = `Bearer ${secret}`;
  if (header.length !== expected.length) return false;
  let difference = 0;
  for (let index = 0; index < expected.length; index++) difference |= header.charCodeAt(index) ^ expected.charCodeAt(index);
  return difference === 0;
}

function bytes(base64) {
  const binary = atob(base64);
  const output = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index++) output[index] = binary.charCodeAt(index);
  return output;
}

const OFFLINE_PAGE = `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Vibe Keeper</title><body style="font:16px system-ui;margin:2rem;line-height:1.6"><h1>电脑未连接中继 · Computer not connected</h1><p>请确认电脑已开机、未休眠，Vibe Keeper 正在运行并已开启 Cloudflare 中继，然后刷新本页。连接失败也可能是网络环境原因。</p><p>Make sure the computer is awake, Vibe Keeper is running with the Cloudflare relay turned on, then reload. The network environment may also block the connection.</p></body></html>`;

function offline(host) {
  return new Response(OFFLINE_PAGE, { status: 503, headers: { ...securityHeaders(host), "Content-Type": "text/html; charset=utf-8" } });
}

function refuse(code) {
  const pair = new WebSocketPair();
  pair[1].accept();
  pair[1].send(JSON.stringify({ t: "error", code }));
  pair[1].close(4404, code);
  return new Response(null, { status: 101, webSocket: pair[0] });
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.pathname === "/") return Response.redirect(new URL("/remote", url).toString(), 302);
    return env.RELAY.get(env.RELAY.idFromName("desktop")).fetch(request);
  },
};

/** One Durable Object per deployment; WebSocket hibernation keeps idle connections free. */
export class Relay {
  constructor(state, env) {
    this.state = state;
    this.env = env;
    this.pending = new Map();
    this.nextAsset = 1;
  }

  /** The most recently accepted desktop socket that is still open. */
  desktop() {
    return this.state.getWebSockets("desktop").filter((socket) => socket.readyState === 1).at(-1) ?? null;
  }

  phone(id) {
    return this.state.getWebSockets(`phone:${id}`).find((socket) => socket.readyState === 1) ?? null;
  }

  newPhoneId() {
    for (;;) {
      const id = crypto.getRandomValues(new Uint32Array(1))[0] >>> 1;
      if (id > 0 && !this.phone(id)) return id;
    }
  }

  async fetch(request) {
    const url = new URL(request.url);
    const upgrade = request.headers.get("Upgrade")?.toLowerCase() === "websocket";
    if (url.pathname === "/v1/relay/desktop") {
      if (!upgrade) return new Response("upgrade required", { status: 426 });
      if (!authorized(request.headers.get("Authorization"), this.env.DESKTOP_TOKEN)) return new Response("unauthorized", { status: 401 });
      // A new desktop connection replaces the old one; its phone sessions cannot continue.
      for (const old of this.state.getWebSockets("desktop")) old.close(4000, "replaced");
      for (const phone of this.state.getWebSockets("phone")) phone.close(4404, "desktop_reconnected");
      const pair = new WebSocketPair();
      this.state.acceptWebSocket(pair[1], ["desktop"]);
      return new Response(null, { status: 101, webSocket: pair[0] });
    }
    if (url.pathname === "/v1/relay/client") {
      if (!upgrade) return new Response("upgrade required", { status: 426 });
      const desktop = this.desktop();
      if (!desktop) return refuse("desktop_offline");
      if (this.state.getWebSockets("phone").length >= MAX_PHONES) return refuse("relay_busy");
      const id = this.newPhoneId();
      const pair = new WebSocketPair();
      this.state.acceptWebSocket(pair[1], ["phone", `phone:${id}`]);
      pair[1].serializeAttachment({ id });
      desktop.send(JSON.stringify({ t: "open", c: id }));
      return new Response(null, { status: 101, webSocket: pair[0] });
    }
    if (url.pathname.startsWith("/v1/")) {
      return new Response(JSON.stringify({ error: { code: "not_found" } }), { status: 404, headers: { ...securityHeaders(url.host), "Content-Type": "application/json" } });
    }
    if (request.method !== "GET" && request.method !== "HEAD") return new Response("method not allowed", { status: 405 });
    return this.asset(url.host, url.pathname, acceptsGzip(request.headers.get("Accept-Encoding")));
  }

  async asset(host, path, gzip = false) {
    const desktop = this.desktop();
    if (!desktop) return offline(host);
    const request = this.nextAsset++;
    const answer = new Promise((resolve) => {
      const timer = setTimeout(() => { this.pending.delete(request); resolve(null); }, ASSET_TIMEOUT_MS);
      this.pending.set(request, (frame) => { clearTimeout(timer); this.pending.delete(request); resolve(frame); });
    });
    desktop.send(JSON.stringify(gzip ? { t: "asset", r: request, p: path, g: true } : { t: "asset", r: request, p: path }));
    const frame = await answer;
    if (!frame) return offline(host);
    if (frame.s !== 200 || typeof frame.b !== "string") return new Response("not found", { status: 404, headers: securityHeaders(host) });
    const headers = { ...securityHeaders(host), "Content-Type": typeof frame.ct === "string" ? frame.ct : "application/octet-stream" };
    if (frame.i === true) headers["Cache-Control"] = IMMUTABLE_ASSET_CACHE;
    if (frame.e === "gzip" && gzip) {
      // The computer compressed it; pass the bytes through instead of letting the runtime re-encode.
      return new Response(bytes(frame.b), { headers: { ...headers, "Content-Encoding": "gzip", Vary: "Accept-Encoding" }, encodeBody: "manual" });
    }
    if (frame.e !== undefined) return new Response("not found", { status: 404, headers: securityHeaders(host) });
    return new Response(bytes(frame.b), { headers });
  }

  async webSocketMessage(socket, message) {
    if (typeof message !== "string" || message.length > MAX_FRAME) {
      socket.close(1009, "unsupported_frame");
      return;
    }
    if (this.state.getTags(socket).includes("desktop")) {
      let frame;
      try { frame = JSON.parse(message); } catch { return; }
      if (frame?.t === "data" && typeof frame.d === "string") this.phone(frame.c)?.send(frame.d);
      else if (frame?.t === "close") this.phone(frame.c)?.close(1000, "closed");
      else if (frame?.t === "asset") this.pending.get(frame.r)?.(frame);
      return;
    }
    const id = socket.deserializeAttachment()?.id;
    const desktop = this.desktop();
    if (!desktop || id === undefined) {
      socket.close(4404, "desktop_offline");
      return;
    }
    desktop.send(JSON.stringify({ t: "data", c: id, d: message }));
  }

  async webSocketClose(socket) {
    this.closed(socket);
  }

  async webSocketError(socket) {
    this.closed(socket);
  }

  closed(socket) {
    if (this.state.getTags(socket).includes("desktop")) {
      for (const phone of this.state.getWebSockets("phone")) phone.close(4404, "desktop_offline");
      return;
    }
    const id = socket.deserializeAttachment()?.id;
    if (id !== undefined) this.desktop()?.send(JSON.stringify({ t: "close", c: id }));
  }
}
