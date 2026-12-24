# Vibe Keeper

[简体中文](README.zh-CN.md)

Manage Codex, Claude Code, Antigravity CLI (`agy`) and pi sessions in one desktop app, and pick them up from your phone's browser.

![Vibe Keeper workbench: files, code, a running Claude Code session and the session list (sample data)](.github/images/workbench-en.png)

## Why Vibe Keeper

- **Close the window, keep the work.** Terminals run outside the desktop window, so closing it does not end the AI tools running in them.
- **Step away from your desk.** Read replies, send messages and answer approvals from your phone's browser.
- **No accidental double sends.** When the app cannot confirm that a message arrived, it asks you to check instead of sending it again.

## Features

Supported actions differ between tools; the app shows what is available. The interface is available in English and Chinese.

### Sessions and terminals

- See local sessions grouped by project, with the latest reply and which ones are working or have a finished reply you haven't seen.
- Start and switch sessions in built-in terminals, or view split panes side by side.
- Draft prompts in a notepad next to the terminal, and translate text there (needs a model configuration with an API key).
- Keep an eye on every session in a small always-on-top window.
- Use a different API address, key and model for each new Codex or Claude Code window, without changing the tool's global settings.

### Phone access

Read conversations, send messages and images, view files, and answer questions and approvals. Off by default; requires pairing.

<img src=".github/images/phone-en.png" alt="Session list and a command approval in the phone browser (sample data)" width="640">

### Automation and notifications

- **Guarding**: continue a session automatically after a failure, following retry rules you set.
- **Scheduled messages**: send once, at an interval, or daily to a session in a built-in terminal.
- **Notifications**: get system notifications, or push to a DingTalk or WeCom group, when a reply finishes or fails.

<img src=".github/images/schedules-en.png" alt="Scheduled tasks (sample data)" width="640">

### Files and Git

- Browse, edit and search project files, with quick open and find and replace.
- Review side-by-side diffs, stage, commit, pull and push.
- Work with branches, stashes, the commit graph and line-by-line blame, and resolve conflicts in a merge editor.

![Reviewing changes side by side (sample data)](.github/images/git-en.png)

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
