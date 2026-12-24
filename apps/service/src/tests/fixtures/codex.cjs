const readline = require("readline");
const { randomUUID, createHash } = require("crypto");
const { join } = require("path");
const { existsSync, readFileSync, writeFileSync, appendFileSync, readdirSync, mkdirSync, renameSync } = require("fs");
const metadataPath = join(process.env.CODEX_HOME, "test-cli-metadata.json");
const metadata = existsSync(metadataPath) ? JSON.parse(readFileSync(metadataPath, "utf8")) : {};
if (process.argv.includes("--version")) {
  writeFileSync(join(process.env.CODEX_HOME, "test-version-probed"), "");
  console.log(metadata.output ?? "codex-cli 0.154.0"); process.exit(metadata.exit ?? 0);
}
const live = process.argv.includes("proxy");
if (live && !metadata.live) process.exit(1);
function respond(value) {
  if (!live) { console.log(JSON.stringify(value)); return; }
  const payload = Buffer.from(JSON.stringify(value));
  const prefix = payload.length < 126 ? Buffer.from([129, payload.length]) : Buffer.from([129, 126, payload.length >> 8, payload.length & 255]);
  process.stdout.write(Buffer.concat([prefix, payload]));
}
function handle(request) {
  if (request.id === undefined) return;
  let result;
  switch (request.method) {
    case "initialize": result = metadata.initialize ?? { userAgent: "service-test", codexHome: process.env.CODEX_HOME }; break;
    case "thread/loaded/list": {
      const path = join(process.env.CODEX_HOME, "test-archives");
      const archived = existsSync(path) ? readFileSync(path, "utf8").split("\n") : [];
      result = { data: readdirSync(join(process.env.CODEX_HOME, "thread-writer-locks")).filter(n => n.endsWith(".lock") && !archived.includes(n.slice(0, -5))).map(n => n.slice(0, -5)) }; break;
    }
    case "thread/read": {
      const path = join(process.env.CODEX_HOME, "test-turn.json");
      const turn = existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : {};
      result = { thread: { id: request.params.threadId, source: "cli", status: { type: turn.status === "inProgress" ? "active" : "idle" } } };
      if (metadata.empty) Object.assign(result.thread, {ephemeral:false, cwd:process.cwd(), turns:[], path:join(process.env.CODEX_HOME,"sessions","rollout-"+request.params.threadId+".jsonl")});
      break;
    }
    case "thread/archive": {
      const native = request.params.threadId;
      const path = join(process.env.CODEX_HOME, "test-close-mode");
      const mode = existsSync(path) ? readFileSync(path,"utf8") : "";
      appendFileSync(join(process.env.CODEX_HOME,"test-close-attempts"),native+"\n");
      if (mode === "rejected") { respond({id:request.id,error:{code:-32600}}); return; }
      mkdirSync(join(process.env.CODEX_HOME,"archived_sessions"), {recursive:true});
      const rollout = join(process.env.CODEX_HOME,"sessions","rollout-"+native+".jsonl");
      if (existsSync(rollout)) renameSync(rollout,join(process.env.CODEX_HOME,"archived_sessions","rollout-"+native+".jsonl"));
      appendFileSync(join(process.env.CODEX_HOME,"test-archives"),native+"\n");
      if (mode === "disconnect") process.exit(0);
      result = mode === "malformed" ? null : {}; break;
    }
    case "thread/resume": result = { thread: { id: request.params.threadId } }; break;
    case "thread/queue/add": result = { queuedSubmission: { id: "queued-service-1", clientUserMessageId: request.params.clientUserMessageId } }; break;
    case "turn/start":
    case "turn/steer": {
      if (!live) { respond({ id: request.id, error: { code: -32600 } }); return; }
      appendFileSync(join(process.env.CODEX_HOME, "test-sends"), JSON.stringify(request.params) + "\n");
      const modePath = join(process.env.CODEX_HOME, "test-send-mode");
      const mode = existsSync(modePath) ? readFileSync(modePath, "utf8") : "";
      if (mode === "disconnect") process.exit(0);
      result = mode === "malformed" ? null : request.method === "turn/steer" ? { turnId: request.params.expectedTurnId } : { turn: { id: "15a11738-0905-4c9f-8896-9dd9379e744b" } }; break;
    }
    case "turn/interrupt": {
      if (!live) { respond({ id: request.id, error: { code: -32600 } }); return; }
      appendFileSync(join(process.env.CODEX_HOME, "test-interrupts"), request.params.turnId + "\n");
      const modePath = join(process.env.CODEX_HOME, "test-interrupt-mode");
      const mode = existsSync(modePath) ? readFileSync(modePath, "utf8") : "";
      if (mode === "disconnect") process.exit(0);
      if (metadata.close) writeFileSync(join(process.env.CODEX_HOME,"test-turn.json"),JSON.stringify({id:request.params.turnId,status:"interrupted",completedAt:123}));
      result = mode === "malformed" ? null : {}; break;
    }
    case "thread/fork": result = { thread: { id: randomUUID() } }; break;
    case "thread/turns/list": { const path = join(process.env.CODEX_HOME, "test-turn.json"); result = { data: [existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : { id: "turn-1", status: "interrupted", completedAt: "2026-09-19T01:00:03Z" }] }; break; }
    default: respond({ id: request.id, error: { code: -32601 } }); return;
  }
  respond({ id: request.id, result });
}
if (!live) {
  readline.createInterface({ input: process.stdin, crlfDelay: Infinity }).on("line", line => handle(JSON.parse(line)));
} else {
  let buffer = Buffer.alloc(0), upgraded = false;
  process.stdin.on("data", chunk => {
    buffer = Buffer.concat([buffer, chunk]);
    if (!upgraded) {
      const end = buffer.indexOf("\r\n\r\n"); if (end < 0) return;
      const key = /Sec-WebSocket-Key: (.+)\r\n/i.exec(buffer.subarray(0, end + 4).toString())[1].trim();
      const accept = createHash("sha1").update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
      process.stdout.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n");
      buffer = buffer.subarray(end + 4); upgraded = true;
    }
    while (buffer.length >= 2) {
      if ((buffer[0] & 15) === 8) process.exit(0);
      let length = buffer[1] & 127, offset = 2;
      if (length === 126) { if (buffer.length < 4) return; length = buffer.readUInt16BE(2); offset = 4; }
      if (length === 127) { if (buffer.length < 10) return; length = Number(buffer.readBigUInt64BE(2)); offset = 10; }
      if (buffer.length < offset + 4 + length) return;
      const mask = buffer.subarray(offset, offset + 4), payload = buffer.subarray(offset + 4, offset + 4 + length);
      for (let i = 0; i < length; i++) payload[i] ^= mask[i % 4];
      buffer = buffer.subarray(offset + 4 + length); handle(JSON.parse(payload.toString()));
    }
  });
}
