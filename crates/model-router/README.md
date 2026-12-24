# Model router

An internal routing library with no third-party dependencies. It does not start an HTTP listener, read configuration or keys, or store conversations.

The caller resolves the exact version and capabilities of the saved configurations, then builds an immutable `Catalog`. `Router::begin` accepts only an explicit target or optional feature, the protocol, the required capabilities and the history affinity. Do not guess capabilities from a model name, or declare unknown history as `Portable`.

Create one `Turn` for each native user turn and keep it across tool continuations. Call `next_attempt` to choose a target and submit upstream; after success, keep using `current`. The next tool HTTP request is not a new turn. Call `commit` **before** sending response headers, any bytes or tool events downstream. Pass errors such as usage limits to `failed`; only `TryNext` allows another choice. Unknown network results, authentication failures and errors after `commit` are never replayed. Call `complete` when the whole user turn ends. Cancelling or dropping the turn returns its concurrency slot.

`History::Pinned` binds the route ID, configuration ID and revision, model and wire API, so that an edited route cannot reuse old server-side state. Incompatible capabilities or history are rejected; the router does not summarize, remove fields or start a new conversation.

Failures are classified only by HTTP status and structured error codes that the adapter allows, never by matching error text. By default, usage limits, rate limits and balance errors can move to another target. Overload, and connection failures where nothing was sent, must be enabled explicitly. 401 and 403 are always rejected first. Each target is tried at most once. Cooldowns are shared across snapshots and can only be extended. A `Retry-After` longer than one hour disables the target for that snapshot.

The concurrency limit counts turns per shared router snapshot: 16 by default, 64 at most. The service must still set global limits on transfers, request bodies and connection pools. The library keeps at most 8 indexes per turn and 128 shared cooldowns, and has no threads, timers, queues or conversation cache.

```sh
cargo test -p vibe-model-router
cargo clippy -p vibe-model-router --all-targets -- -D warnings
```
