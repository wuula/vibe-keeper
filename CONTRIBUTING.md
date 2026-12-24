# Contributing

Issues and pull requests are welcome in English or Chinese. Please write commit messages in English.

## Making a change

1. For larger features or behavior changes, open an issue first.
2. Set up your environment with the [development guide](DEVELOPMENT.md) and branch from `main`.
3. Keep each pull request to one topic. Add tests for behavior changes.
4. Run the checks related to your change, and say in the pull request what you ran and what happened.
5. Use `type(scope): summary` for commit messages, for example `fix(web): keep the session list scroll position`.

## Checks

```sh
# Web
npm --prefix apps/web run typecheck
npm --prefix apps/web test

# Rust (build the web app first: npm --prefix apps/web run build)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace

# Architecture boundaries
node scripts/check-boundaries.mjs
```

## Code layout

- `apps/web/src/features/` holds the web app by feature. Shared components go in `components/`, app setup in `app/`, and shared models and service bridges in `lib/`. Unit tests sit next to the code.
- `apps/` contains entry points and `crates/` contains the business logic. Shared code must not check the operating system directly; platform differences belong in `crates/platform`.
- After changing a protocol, regenerate the schemas in `contracts/`:

  ```sh
  cargo run -q -p vibe-protocol --example export_schema -- contracts/protocol-v1.schema.json
  cargo run -q -p vibe-remote --example export_remote_schema -- contracts/remote-v1.schema.json
  ```

- Source strings in the interface are written in Chinese and translated to English in the code. Add both when you add text.
- Comments such as `ADR0559` or `M11-T158` refer to the maintainer's private design notes. You do not need them, and new code does not need such references.

Do not commit build output, credentials, runtime databases or real conversations. Report vulnerabilities privately, as described in the [security policy](SECURITY.md).

By contributing, you agree to publish your work under the [MIT License](LICENSE).
