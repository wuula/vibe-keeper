# Vibe Keeper

[简体中文](README.zh-CN.md)

**All your AI coding tools in one place, and on your phone.**

Vibe Keeper is a desktop workbench for people who code with AI command-line tools. It runs the Codex, Claude Code, Antigravity CLI (`agy`) and pi you already have installed, and keeps the sessions, terminals, files and Git of all your projects together, so you can see at a glance what is working and what has finished.

Away from your desk, use your phone's browser to follow progress, send messages, answer approvals, or start a new session with a different model. Failed tasks can retry automatically, and you get notified when work is done. When one tool runs out of quota, take the context to another and carry on.

[![Watch the 42-second demo: approving a command from a phone (sample data)](site/video/poster-en.webp)](https://vibekeeper.app/video/demo-en.mp4)

[Watch the 42-second demo](https://vibekeeper.app/video/demo-en.mp4) · [Website](https://vibekeeper.app) · [Download](https://vibekeeper.app/#install)

![Vibe Keeper workbench: files, code, a running Claude Code session and the session list (sample data)](.github/images/workbench-en.png)

## Why Vibe Keeper

- **Made for CLI users.** Built-in terminals run the original CLIs you already have, with your existing sign-in, MCP servers, plugins and project rules by default. Slash commands work as usual, and new CLI features are there as soon as you update. Vibe Keeper adds the session list, phone access, notifications and automatic retries on top.
- **Keep going from your phone.** Follow the conversations on your computer in near real time, send messages, answer approvals and start new sessions from your phone's browser. The computer must stay on and awake.
- **Switch models from your phone.** Got a new API key while you're out? Enter its address, key and model on your phone and start a session right away. Each session can use its own configuration.
- **Change tools, keep the conversation.** When one tool fails or runs out of quota, take the context to another and carry on. The original session is not changed.
- **Retry errors automatically.** Set which errors to retry, how long to wait, how many times, and when to stop.
- **Get told when it's done.** All four tools can notify you when a reply finishes or fails, on your computer and on your phone, so you don't have to keep checking terminals. Choose from system notifications, phone browser notifications, DingTalk, WeCom, Discord, Slack, Telegram and ntfy.
- **Start work on a schedule.** Pick an open session or create a new terminal on the spot, write your prompt, and have it sent once, at an interval, or daily.

## Features

Supported actions differ between tools; the app shows what is available. The interface is available in English and Chinese.

### Sessions and terminals

- See local sessions grouped by project, including ones started in a system terminal or IDE, with the latest reply and which ones are working or have a finished reply you haven't seen.
- Start and switch sessions in built-in terminals, or view split panes side by side. Tasks in them continue after you close or quit Vibe Keeper; reopen it to carry on.
- When the app cannot confirm that a message arrived, it asks you to check instead of sending it again.
- Draft prompts in a notepad next to the terminal, and translate text there or by selecting it in the terminal (needs a model configuration with an API key).
- Keep an eye on every session in a small always-on-top window.
- Save configurations with their own API address, key and model, and choose one for each new session without changing the tool's global settings (these sessions do not automatically include your globally installed MCP servers and plugins).
- Continue a conversation in another tool or configuration. Context is carried over directly where supported; otherwise, including when switching to `agy`, you paste a handoff note into the new window. The original session is not changed.
- Move a session started in a system terminal or IDE into a built-in terminal, with its context.

<img src=".github/images/switch-en.png" alt="Moving a Codex conversation to Claude Code with its context (sample data)" width="640">

### Phone access

Read conversations, send messages and images, view files, answer questions and approvals, and start sessions. Stop a reply in progress, turn automatic continuation after failures on or off, and compact the context when a conversation gets long (not available for `agy`). You can also add and edit model configurations, including advanced ones. Off by default; requires pairing.

<img src=".github/images/phone-en.png" alt="Session list and a command approval in the phone browser (sample data)" width="640">

Add a model configuration on the phone, then start a session with it:

<img src=".github/images/phone-model-en.png" alt="Adding a model configuration on the phone and starting a session with it (sample data)" width="640">

### Automation and notifications

- **Guarding**: continue a session automatically after a failure, following rules you set for matching errors, wait time, number of retries and when to stop.
- **Scheduled messages**: send once, at an interval, or daily to a session in a built-in terminal. You can open a new terminal while creating the task; it must stay open until the message is sent.
- **Notifications**: get system notifications, phone browser notifications (HTTPS address required), or messages through DingTalk, WeCom, Discord, Slack, Telegram or ntfy when a reply finishes or fails.

<img src=".github/images/retry-en.png" alt="Retry rules: matching errors, wait time, attempts and stop conditions (sample data)" width="420">

<img src=".github/images/schedules-en.png" alt="Scheduled tasks (sample data)" width="640">

<img src=".github/images/notify-en.png" alt="Push channels in the notification settings (sample data)" width="640">

### Files and Git

- Browse, edit and search project files, with quick open and find and replace.
- Review side-by-side diffs, stage, commit, pull and push.
- Work with branches, stashes, the commit graph and line-by-line blame, and resolve conflicts in a merge editor.

![Reviewing changes side by side (sample data)](.github/images/git-en.png)

## Status

Development preview. Download an installer or run it from source.

| Platform | Status |
|---|---|
| macOS 13+ | Main development and test platform |
| Windows 10 22H2 / 11 x64 | Builds; features not yet verified on real devices |
| Linux | Not supported |

## Install

Download it from [Releases](https://github.com/wuula/vibe-keeper/releases). Do not use installers from anywhere else.

**The installers are not signed yet**, so your system blocks the first launch until you allow it:

- **macOS**: drag the app to Applications, open it once and choose "Done" in the warning. Then go to System Settings → Privacy & Security, scroll down and choose "Open Anyway". You should only need to do this once: later versions install from Settings → About inside the app, and your built-in terminals keep running.
- **Windows**: if "Windows protected your PC" appears, choose "More info → Run anyway". Updates are downloaded and installed by hand for now, so the prompt may appear again.

If you would rather check first, compare the file with the SHA-256 manifest in Releases, or run it from source.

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

A paired phone can send messages to the AI tools on your computer, answer their approval requests, and read and change saved model configurations, including API keys and commands they run. Pair only your own devices, and revoke a lost phone on the computer right away. The LAN and self-hosted HTTP entries are not encrypted; use them only on networks you trust. See the [security policy](SECURITY.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and [DEVELOPMENT.md](DEVELOPMENT.md).

## Community

- [Reddit (r/SideProject)](https://www.reddit.com/r/SideProject/comments/1yt7umi/i_built_vibe_keeper_manage_claude_code_codex_and/)
- [LINUX DO](https://linux.do/t/topic/3429467)
- [GitHub Issues](https://github.com/wuula/vibe-keeper/issues)

## License

[MIT](LICENSE). Third-party dependencies keep their own licenses.

Vibe Keeper is an independent project, not affiliated with OpenAI, Anthropic or Google. Their names and logos belong to their respective owners.
