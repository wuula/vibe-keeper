import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const [command, args] = process.platform === "win32"
  ? ["powershell.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", `${root}/scripts/dev-client.ps1`]]
  : ["sh", [`${root}/scripts/dev-client.sh`]];
const child = spawn(command, args, { stdio: "inherit", cwd: root });
child.on("error", (error) => { console.error(error.message); process.exitCode = 1; });
child.on("exit", (code) => { process.exitCode = code ?? 1; });
