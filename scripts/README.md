# Scripts

| Script | Purpose |
|---|---|
| `dev-client.mjs`, `dev-client.sh`, `dev-client.ps1` | Start the desktop app for development; see the [development guide](../DEVELOPMENT.md) |
| `run-macos-dev-app.sh` | Used by the macOS development entry point to run the app |
| `clean-dev-target.sh` | Used by `dev-client.sh` to clean a `target/` folder larger than 12 GiB |
| `dev-windows-processes.ps1`, `dev-windows-notifications.ps1` | Windows development process ownership and notification identity |
| `check-boundaries.mjs` | Check that shared crates stay platform-independent |
| `test-product-e2e.mjs` | Test the service, terminal host and CLI together in isolation |
| `test-remote-browser.mjs` | Test the web page embedded in the service in a real browser |
| `release/` | Packaging and release manifests, used by the release workflow |

Files named `*.test.*` test the scripts beside them.

Schemas are exported by the example programs in `crates/protocol/examples/` and `crates/remote/examples/`.
