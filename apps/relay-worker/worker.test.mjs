// Unit tests for the relay Worker with an in-memory Durable Object state (run with `node --test`).
import assert from "node:assert/strict";
import test from "node:test";

class FakeSocket {
  constructor() { this.sent = []; this.readyState = 1; this.closedWith = null; this.attachment = undefined; }
  accept() {}
  send(message) { assert.equal(this.readyState, 1, "send on an open socket"); this.sent.push(message); }
  close(code, reason) { this.readyState = 3; this.closedWith = { code, reason }; }
  serializeAttachment(value) { this.attachment = structuredClone(value); }
  deserializeAttachment() { return this.attachment; }
}

class FakeResponse {
  constructor(body, init = {}) { this.body = body; this.status = init.status ?? 200; this.headers = init.headers ?? {}; this.webSocket = init.webSocket; this.encodeBody = init.encodeBody; }
  static redirect(url, status) { return new FakeResponse(null, { status, headers: { Location: url } }); }
}

globalThis.Response = FakeResponse;
globalThis.WebSocketPair = class { constructor() { return [new FakeSocket(), new FakeSocket()]; } };

const { Relay, acceptsGzip, authorized, default: worker } = await import("./worker.js");

class FakeState {
  constructor() { this.sockets = []; }
  acceptWebSocket(socket, tags) { this.sockets.push({ socket, tags }); }
  getWebSockets(tag) { return this.sockets.filter((entry) => entry.tags.includes(tag)).map((entry) => entry.socket); }
  getTags(socket) { return this.sockets.find((entry) => entry.socket === socket)?.tags ?? []; }
}

const SECRET = "s".repeat(43);
function req(path, headers = {}, method = "GET") {
  const map = new Map(Object.entries(headers).map(([key, value]) => [key.toLowerCase(), value]));
  return { url: `https://relay.example.workers.dev${path}`, method, headers: { get: (name) => map.get(name.toLowerCase()) ?? null } };
}
const relay = () => new Relay(new FakeState(), { DESKTOP_TOKEN: SECRET });
const upgrade = { Upgrade: "websocket" };
const server = (relayInstance, tag) => relayInstance.state.getWebSockets(tag).at(-1);

test("bearer comparison requires the exact long secret", () => {
  assert.equal(authorized(`Bearer ${SECRET}`, SECRET), true);
  assert.equal(authorized(`Bearer ${SECRET}x`, SECRET), false);
  assert.equal(authorized("Bearer short", "short"), false);
  assert.equal(authorized(null, SECRET), false);
});

test("desktop connection requires the deployment token", async () => {
  const instance = relay();
  assert.equal((await instance.fetch(req("/v1/relay/desktop", { ...upgrade, Authorization: "Bearer wrong" }))).status, 401);
  assert.equal((await instance.fetch(req("/v1/relay/desktop", { Authorization: `Bearer ${SECRET}` }))).status, 426);
  assert.equal((await instance.fetch(req("/v1/relay/desktop", { ...upgrade, Authorization: `Bearer ${SECRET}` }))).status, 101);
  assert.ok(instance.desktop());
});

test("phones are refused while the computer is offline", async () => {
  const instance = relay();
  const response = await instance.fetch(req("/v1/relay/client", upgrade));
  assert.equal(response.status, 101);
  // The refusal is sent on the server end of the pair and closes it.
  const page = await instance.fetch(req("/remote"));
  assert.equal(page.status, 503);
  assert.match(page.body, /电脑未连接中继/);
});

test("frames are forwarded opaquely in both directions with connection numbers", async () => {
  const instance = relay();
  await instance.fetch(req("/v1/relay/desktop", { ...upgrade, Authorization: `Bearer ${SECRET}` }));
  const desktop = server(instance, "desktop");
  await instance.fetch(req("/v1/relay/client", upgrade));
  const phone = server(instance, "phone");
  const { id } = phone.deserializeAttachment();
  assert.deepEqual(JSON.parse(desktop.sent.at(-1)), { t: "open", c: id });
  await instance.webSocketMessage(phone, '{"t":"hello"}');
  assert.deepEqual(JSON.parse(desktop.sent.at(-1)), { t: "data", c: id, d: '{"t":"hello"}' });
  await instance.webSocketMessage(desktop, JSON.stringify({ t: "data", c: id, d: '{"t":"welcome"}' }));
  assert.equal(phone.sent.at(-1), '{"t":"welcome"}');
  await instance.webSocketMessage(phone, new ArrayBuffer(4));
  assert.equal(phone.closedWith.code, 1009);
  await instance.webSocketClose(phone);
  assert.deepEqual(JSON.parse(desktop.sent.at(-1)), { t: "close", c: id });
});

test("assets come from the computer with security headers; API paths are not served over HTTP", async () => {
  const instance = relay();
  await instance.fetch(req("/v1/relay/desktop", { ...upgrade, Authorization: `Bearer ${SECRET}` }));
  const desktop = server(instance, "desktop");
  const pending = instance.fetch(req("/remote"));
  await new Promise((resolve) => setImmediate(resolve));
  const asked = JSON.parse(desktop.sent.at(-1));
  assert.deepEqual({ t: asked.t, p: asked.p }, { t: "asset", p: "/remote" });
  await instance.webSocketMessage(desktop, JSON.stringify({ t: "asset", r: asked.r, s: 200, ct: "text/html", b: btoa("<html>") }));
  const page = await pending;
  assert.equal(page.status, 200);
  assert.equal(new TextDecoder().decode(page.body), "<html>");
  assert.match(page.headers["Content-Security-Policy"], /connect-src 'self' wss:\/\/relay\.example\.workers\.dev/);
  assert.match(page.headers["Content-Security-Policy"], /media-src 'self' blob:;/);
  assert.equal(page.headers["Cache-Control"], "no-store");
  assert.equal((await instance.fetch(req("/v1/sessions"))).status, 404);
  assert.equal((await instance.fetch(req("/remote", {}, "POST"))).status, 405);
});

test("a reconnecting computer replaces the old one and ends its phone sessions", async () => {
  const instance = relay();
  await instance.fetch(req("/v1/relay/desktop", { ...upgrade, Authorization: `Bearer ${SECRET}` }));
  const first = server(instance, "desktop");
  await instance.fetch(req("/v1/relay/client", upgrade));
  const phone = server(instance, "phone");
  await instance.fetch(req("/v1/relay/desktop", { ...upgrade, Authorization: `Bearer ${SECRET}` }));
  assert.equal(first.closedWith.code, 4000);
  assert.equal(phone.closedWith.reason, "desktop_reconnected");
  assert.notEqual(instance.desktop(), first);
});

test("the root redirects to the remote page", async () => {
  const response = await worker.fetch(req("/"), {});
  assert.equal(response.status, 302);
  assert.equal(response.headers.Location, "https://relay.example.workers.dev/remote");
});

test("ADR0520: hashed assets pass through gzip and are cacheable; pages stay no-store", async () => {
  assert.equal(acceptsGzip("br, gzip;q=0.8"), true);
  assert.equal(acceptsGzip("gzip;q=0"), false);
  assert.equal(acceptsGzip("identity"), false);
  assert.equal(acceptsGzip(null), false);
  const instance = relay();
  await instance.fetch(req("/v1/relay/desktop", { ...upgrade, Authorization: `Bearer ${SECRET}` }));
  const desktop = server(instance, "desktop");

  const pending = instance.fetch(req("/assets/index-Ab12Cd34.js", { "Accept-Encoding": "gzip, br" }));
  await new Promise((resolve) => setImmediate(resolve));
  const asked = JSON.parse(desktop.sent.at(-1));
  assert.deepEqual({ p: asked.p, g: asked.g }, { p: "/assets/index-Ab12Cd34.js", g: true });
  await instance.webSocketMessage(desktop, JSON.stringify({ t: "asset", r: asked.r, s: 200, ct: "text/javascript", b: btoa("GZ"), e: "gzip", i: true }));
  const asset = await pending;
  assert.equal(asset.headers["Content-Encoding"], "gzip");
  assert.equal(asset.headers["Cache-Control"], "private, max-age=31536000, immutable");
  assert.equal(asset.encodeBody, "manual");
  assert.equal(new TextDecoder().decode(asset.body), "GZ");

  // A phone without gzip asks without `g`; an older computer answers the original bytes.
  const plainPending = instance.fetch(req("/remote"));
  await new Promise((resolve) => setImmediate(resolve));
  const plainAsk = JSON.parse(desktop.sent.at(-1));
  assert.equal(plainAsk.g, undefined);
  await instance.webSocketMessage(desktop, JSON.stringify({ t: "asset", r: plainAsk.r, s: 200, ct: "text/html", b: btoa("<html>") }));
  const page = await plainPending;
  assert.equal(page.headers["Cache-Control"], "no-store");
  assert.equal(page.headers["Content-Encoding"], undefined);

  // An encoding the phone did not ask for is never passed on.
  const strayPending = instance.fetch(req("/assets/x-Ab12Cd34.css"));
  await new Promise((resolve) => setImmediate(resolve));
  const strayAsk = JSON.parse(desktop.sent.at(-1));
  await instance.webSocketMessage(desktop, JSON.stringify({ t: "asset", r: strayAsk.r, s: 200, ct: "text/css", b: btoa("GZ"), e: "gzip", i: true }));
  assert.equal((await strayPending).status, 404);
});
