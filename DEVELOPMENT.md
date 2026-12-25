# Development guide

## Requirements

- macOS 13+, or Windows 10 22H2 / 11 x64
- Rust, at the version pinned in `rust-toolchain.toml`
- Node.js 20.19 or later and npm 10+
- The [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/)

On Windows, install the "Desktop development with C++" workload of Visual Studio Build Tools and the WebView2 Runtime.

## Architecture

| Part | Role |
|---|---|
| `apps/desktop` | Tauri desktop shell |
| `apps/web` | React interface for the desktop and the phone browser |
| `apps/service` | Per-user background service; the only writer of the SQLite database |
| `apps/terminal-host` | Owns one terminal per process, so terminals outlive the desktop and the service |
| `apps/cli` | Command line client |
| `apps/relay-worker` | Optional Cloudflare relay |
| `crates/` | Business logic, tool integrations, platform code, protocol, remote access and storage |

The desktop and CLI talk to the service over a local socket or named pipe limited to the current user. The service checks the identity of a target before every action, and never automatically repeats an action whose result is unknown.

## Running the desktop app

```sh
npm --prefix apps/web ci
npm run dev:client
```

- The command builds debug binaries and opens "Vibe Keeper Dev". It does not create an installer.
- It stops older development instances started from the same directory.
- Web changes reload automatically, and Tauri rebuilds the desktop shell. After changing the service, terminal host or CLI, run the command again.
- The phone page is embedded in the service, so run the command again and refresh the phone after web changes.
- On macOS, a default `target/` folder larger than 12 GiB is cleaned before building.
- On Windows, the command also installs missing web dependencies, sets up the MSVC x64 tools for the current process, and registers a notification identity for the current user.

The development app and an installed app share the same user data and service endpoint. If another service is using the endpoint on Windows, stop it with that installation's `vibe-keeper.exe service stop`.

## Tests

```sh
npm --prefix apps/web run typecheck
npm --prefix apps/web test
npm --prefix apps/web run build

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

Build the web app before building the Rust service, because the service embeds it. Do not run the two at the same time.

See the [script index](scripts/README.md) for the other tools.

## Packaging

`scripts/release/build-macos.sh` and `scripts/release/build-windows.ps1` build preview packages from a clean working tree. Set `VIBE_UPDATE_REPOSITORY=owner/repo` to choose the GitHub repository used by the in-app version check.

macOS builds use a fixed self-signed certificate and an update key when they exist. Create them once with `scripts/release/create-release-keys.sh`; they are stored outside the repository, so back them up. The public update key belongs in `apps/desktop/src-tauri/tauri.release.macos.conf.json`. Without the keys, the build still works but cannot update from inside the app.

The release workflow reads the same keys from the repository secrets `MACOS_CERT_P12` (base64), `MACOS_CERT_PASSWORD`, `UPDATE_KEY` and `UPDATE_KEY_PASSWORD`. Every release needs a higher version number, or existing installs will not offer it.
