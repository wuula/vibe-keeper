import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const core = join(root, "crates/core");
const remote = join(root, "crates/remote");
const failures = [];

function files(directory) {
  return readdirSync(directory).flatMap((name) => {
    const path = join(directory, name);
    return statSync(path).isDirectory() ? files(path) : [path];
  });
}

for (const file of files(core)) {
  const source = readFileSync(file, "utf8");
  const forbidden = [
    ["cfg(target_os", "core must not branch on the operating system"],
    ["vibe_platform::macos", "core must not import the macOS implementation"],
    ["vibe_platform::windows", "core must not import the Windows implementation"],
    ["vibe-platform-macos", "core must not depend on a macOS implementation crate"],
    ["vibe-platform-windows", "core must not depend on a Windows implementation crate"],
  ];
  for (const [needle, message] of forbidden) {
    if (source.includes(needle)) {
      failures.push(`${relative(root, file)}: ${message}`);
    }
  }
}

for (const file of files(remote)) {
  const source = readFileSync(file, "utf8");
  const forbidden = [
    ["cfg(target_os", "remote must not branch on the operating system"],
    ["vibe_platform::", "remote must not import platform implementations"],
    ["std::os::", "remote must not call operating-system-specific APIs"],
  ];
  for (const [needle, message] of forbidden) {
    if (source.includes(needle)) {
      failures.push(`${relative(root, file)}: ${message}`);
    }
  }
}

if (failures.length > 0) {
  console.error(failures.join("\n"));
  process.exit(1);
}

console.log(
  "Architecture boundary check passed (core and remote remain platform-independent).",
);
