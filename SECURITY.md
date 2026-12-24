# Security policy

## Reporting a vulnerability

Please do **not** open a public issue. Use **Security → Report a vulnerability** in this repository, and include the affected commit or version, platform, steps to reproduce, and impact. Leave out real keys, tokens and conversation content.

## Supported versions

The project is a development preview. Only the latest code on `main` receives fixes.

## What to know before using it

- **Remote access is off by default.** A paired device can read sessions, message the AI tools on your computer and answer their approvals, so it can indirectly cause actions there. Pair only your own devices, turn access off when you do not need it, and revoke lost devices immediately.
- **LAN and self-hosted HTTP entries are not encrypted.** Others on the network may be able to read pairing codes, cookies and conversations. Prefer Tailscale with HTTPS.
- **The Cloudflare relay runs in your own account** and its messages are end-to-end encrypted. The phone web page is served by that account's Worker, so whoever controls the account can alter the page.
- **Some features send content to third parties.** Chat and push notifications can include project paths and reply excerpts. Translation sends the chosen text to the model service you select.
- **Preview packages are unsigned.** The SHA-256 manifest shows whether files match, not who published them.
