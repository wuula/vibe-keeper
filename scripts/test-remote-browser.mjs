// Receives only the isolated test Service's URL/pairing code over stdin, never argv or logs.
import tls from "node:tls";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { mkdir } from "node:fs/promises";
const root = resolve(import.meta.dirname, "..");
const require = createRequire(resolve(root, "apps/web/package.json"));
const { chromium } = require("@playwright/test");
let payload = "";
for await (const chunk of process.stdin) payload += chunk;
const { address, code, certificate } = JSON.parse(payload);
const origin = `${certificate ? "https" : "http"}://${address}`;
if (certificate) {
  const parsed = new URL(origin);
  await new Promise((resolve, reject) => {
    const socket = tls.connect({ host: parsed.hostname, port: Number(parsed.port), rejectUnauthorized: false }, () => {
      const actual = socket.getPeerCertificate().fingerprint256;
      socket.end();
      actual === certificate.sha256 ? resolve() : reject(new Error("TLS certificate fingerprint mismatch"));
    });
    socket.on("error", reject); socket.setTimeout(5000, () => { socket.destroy(); reject(new Error("TLS timeout")); });
  });
}
const browser = await chromium.launch();
try {
  // The assertions below use Simplified Chinese copy. When the workspace preference is `auto` the
  // interface language follows the browser, and Playwright's default context reports `en-US` even on
  // a Chinese host, so pin the locale.
  const page = await browser.newPage({ locale: "zh-CN", ignoreHTTPSErrors: Boolean(certificate), viewport: { width: 1280, height: 900 } });
  await page.goto(`${origin}/remote`);
  await page.getByRole("textbox", { name: "配对码" }).fill(code);
  await page.getByRole("button", { name: "配对并连接" }).click();
  // The page only exposes AI sessions; the authenticated terminal transport is covered by the Rust
  // WebSocket assertions in this same test, so the browser smoke never consumes terminal output.
  await page.getByRole("region", { name: "AI 会话列表" }).waitFor();
  if (await page.getByRole("textbox", { name: "远程终端输入" }).count() !== 0) throw new Error("remote page still exposes the terminal view");
  const sessions = await page.request.get(`${origin}/v1/sessions`);
  if (!sessions.ok() || sessions.headers()["cache-control"] !== "no-store") throw new Error("session response security failed");
  const cookies = await page.context().cookies();
  if (!cookies.some((cookie) => cookie.name === "vibe_device" && cookie.httpOnly && cookie.sameSite === "Strict" && (!certificate || cookie.secure))) throw new Error("missing protected device cookie");
  await mkdir(resolve(root, "apps/web/test-results"), { recursive: true });
  await page.screenshot({ path: resolve(root, "apps/web/test-results/real-remote-browser.png"), fullPage: true });
  await page.getByRole("button", { name: "更多操作" }).click();
  await page.getByRole("button", { name: "退出此设备" }).click();
  await page.getByRole("heading", { name: "连接你的工作空间" }).waitFor();
  if ((await page.request.get(`${origin}/v1/sessions`)).status() !== 401) throw new Error("logout did not revoke browser session access");
  if ((await page.request.get(`${origin}/v1/terminals`)).status() !== 401) throw new Error("logout did not revoke browser terminal access");
  console.log("Real browser → embedded Service assets → pairing → AI session list → protected cookie → logout passed.");
} finally { await browser.close(); }
