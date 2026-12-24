# Vibe Keeper

[简体中文](README.zh-CN.md)

Manage Codex, Claude Code, Antigravity CLI (`agy`) and pi sessions in one desktop app, and pick them up from your phone's browser.

![Vibe Keeper desktop window (sample data)](.github/images/desktop.png)

- **Sessions**: see local AI sessions, conversations and reply status in one place.
- **Built-in terminals**: start and switch sessions inside the app. Closing the desktop window does not end the AI tools running in them.
- **Phone access**: read conversations, send messages, and answer questions and approvals from a phone browser. Off by default; requires pairing.
- **Guarding and schedules**: continue automatically after a failure, or send messages at set times.
- **Workbench**: file browsing and editing, search, and everyday Git operations.

Supported actions differ between tools; the app shows what is available. The interface is available in English and Chinese.

## Status

Development preview. **There are no downloadable installers yet**, so you need to run it from source.

| Platform | Status |
|---|---|
| macOS 13+ | Main development and test platform |
| Windows 10 22H2 / 11 x64 | Builds; features not yet verified on real devices |
| Linux | Not supported |

## Run from source

You need Rust (version in `rust-toolchain.toml`), Node.js 20.19+, npm 10+, and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/).

```sh
npm --prefix apps/web ci
npm --prefix apps/web run build
npm run dev:client
```

The first build is slow. The development entry point replaces any older development instance running from the same directory. To look at the interface only, run `npm --prefix apps/web run dev`; the browser preview uses sample data.

## Getting started

1. Install and sign in to at least one AI tool. If a tool is missing, the new-session dialog shows its install command.
2. Create a session: choose a project folder, an AI tool and a configuration.
3. Sessions you start in a system terminal or IDE also appear in the list. For Claude, pi and `agy`, first turn on external terminal integration on the AI tools page in global settings.

**Phone access**: on the remote connection page, choose Tailscale (recommended), your local network, your own server or a Cloudflare relay. Generate a pairing code, open the address shown on your phone, and enter the code. The computer must stay awake.

**When a result is unknown**: the app never resends automatically. Check the terminal to see whether the message arrived before sending it again.

## Security

A paired phone can send messages to the AI tools on your computer and answer their approval requests, so pair only your own devices. The LAN and self-hosted HTTP entries are not encrypted; use them only on networks you trust. See the [security policy](SECURITY.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and [DEVELOPMENT.md](DEVELOPMENT.md).

## License

[MIT](LICENSE). Third-party dependencies keep their own licenses.

Vibe Keeper is an independent project, not affiliated with OpenAI, Anthropic or Google. Their names and logos belong to their respective owners.
