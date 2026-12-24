# Shared model gateway

Internal transport for M09-T02 (ADR0281).
It is opt-in: the macOS development product can create managed routing terminals.
Ordinary existing terminals are never enrolled. Product integration is governed by
ADR0300; release and
Windows admission remain closed. The sections below retain the staged internal API
validation notes; current native versions and product limits are defined by
ADR0291 and
ADR0299.

Trusted Rust composition resolves exact saved configuration revisions with
`ServiceServer::prepare_model_gateway(spec, limits).await`, then explicitly calls
`PreparedGateway::start().await`. One listener serves both native APIs at its returned
loopback address: `POST /v1/responses` and `POST /v1/messages`.

Before a real user turn, the adapter calls `RunningGateway::grant_turn(&request)`.
It keeps the returned `TurnLease` through every HTTP request and tool continuation
in that turn, using its token as Bearer authentication (or Messages `x-api-key`).
Dropping/revoking the lease cancels the turn; response EOF permits another request
with the same lease and route. A new HTTP request never establishes a new user turn.
The native adapter must supply verified history affinity and required capabilities.
Reliable native turn identity, model compatibility and client retry behavior are
M09-T03 acceptance requirements; ordinary terminals must not be enrolled implicitly.

Only fully understood saved connections are accepted. Codex uses Responses; Claude
uses Messages. Extra native settings, helpers, environment credentials and conflicting
authentication fail explicitly. This module does not convert protocols. Running
snapshots retain their selected connection if a saved template is edited or removed.

Default limits are 32 connections, 8 active HTTP exchanges, 16 turn leases, 512 KiB
request bodies, 16 KiB error bodies and 32 MiB total response bytes. Leases expire after
15 minutes; requests after 180 seconds, idle upstream reads after 45 seconds, request
bodies after 10 seconds and request headers after 5 seconds. `Limits` validates hard
caps. Upstream chunks are pulled by downstream demand without a full response cache.
Concurrent requests using the same lease are rejected. Shutdown revokes all grants
and joins owned connection tasks.

Only fixed native paths and target authentication are sent upstream. Environment
proxies, redirects and transport retries are disabled. Responses commit the turn
before downstream headers are exposed. Quota fallback follows the router policy;
unknown sending outcomes, authentication failures and committed output do not replay
against a backup. Errors omit upstream bodies, addresses and credentials.

Tests use synthetic credentials, temporary saved configurations and local fake
upstreams. They do not establish production memory, latency, installation size,
cross-platform native behavior or existing Claude TUI hot switching.

## Native association (M09-T03 in progress)

For the measured Codex 0.165.0 contract, trusted composition may create a
`CodexClientLease` with `grant_codex_client`. Its token is retained by that native
client, without creating any HTTP turn. A verified native `turn/started` event must
authorize the exact thread/turn using `begin_turn` when it is already known.
For a newly requested turn, call `arm_turn(thread, request)` **before** forwarding
`turn/start`, retain its `CodexStartLease`, and call `confirm(identity)` only from
the owned native connection. An early HTTP request can wait for that confirmation;
it never creates routing policy. Each request must then
carry matching root-turn `x-codex-turn-metadata`. Missing, duplicate, stale, subagent
and unknown request identities fail closed; metadata is never sent upstream.
One client has one active logical turn, including all tool continuations. Direct
leases and native clients share the same grant capacity; there is no new worker.

The confirmation barrier defaults to 5 seconds (`native_start_timeout`, hard cap
10 seconds), measured from the trusted intent and bounded by its turn TTL. Only
one intent or active turn and one pending HTTP waiter are allowed per client.
Waiting holds an existing global request permit, reads no body and sends nothing
upstream. Cancellation/drop/shutdown wakes or drops the waiter; late confirmation
and stale handles cannot revive or erase a newer intent. No task, process or periodic
sweeper is added. An unused expired intent is rejected on confirmation and reclaimed
on the next start or owner drop. Installed Codex tests intentionally let HTTP arrive
before confirmation. Production native startup and TUI enrollment remain pending.
See ADR0283.

Keep the `CodexTurnLease` until the matching native terminal event. HTTP EOF changes
the receipt to `AwaitingContinuation`. `finish(identity, outcome)` records a verified
native result; successful completion while an exchange is active is rejected. Drop
or disconnection cancels the old turn, and an old handle cannot cancel a later one.
`TurnReceipt` exposes bounded exact attempts, committed writer, completed response
count and phase, excluding keys, addresses and content. It cannot establish the
actual model implementation behind a relay. Direct `TurnLease` has equivalent
receipt/finish methods for an owned per-turn native process.

Claude's native SDK uses the fixed Messages query `?beta=true`; that exact query is
accepted and removed before forwarding. Other queries are rejected. Isolated native
tests cover Codex same-process/thread tool continuity and 429 fallback, plus Claude
separate-process `-p --resume` continuity with a fresh lease per process. The tests
use distinct local upstream credentials and synthetic model names, not paid models.

Run installed-native tests explicitly with `VK_ROUTING_CODEX` and
`VK_ROUTING_CLAUDE` set to absolute executable paths, using
`cargo test -p vibe-service --lib --offline model_gateway::tests::native::installed -- --ignored`.
Normal test runs skip the installed-native opt-in tests. Child environments are cleared;
test homes and all upstreams are temporary/loopback. Local client tokens are passed
through child environment variables, not written into configuration files.

The owned stdio adapter now supplies the admission acknowledgement and verified
startup with an explicit, version-matched capability catalog. Real provider capability
sources, durable restoration and product snapshot lifecycle remain T03 work. Native tests own an app-server
connection; they do not prove existing Codex/Claude TUI enrollment or hot switching.
No default startup, public RPC, real terminal or UI is enrolled by this module.


## Owned Codex stdio connection (M09-T03 in progress)

`CodexStdioConnection::spawn(command, fresh_client_lease)` consumes a command prepared
by trusted composition and starts its own `app-server --stdio`. It exclusively owns
that child's pipes, adds the local capability in the child environment, and manages
revocation/exit. It does not attach an existing terminal or start a global daemon.
The caller must still validate the exact executable version, private native home,
project override precedence and model/parameter catalog before production enrollment.

Drive `request("initialize", ...)`, `next()`, then `initialized()`. Bounded ordinary
control requests use `request`; inference starts only through `start_turn`, which
registers routing before writing native input. `next()` confirms routing only after
both the matching start RPC response and native started event agree on thread/turn,
in either order. Rejected starts revoke their intent without retry. Other inference
entry points (steer/review/compaction) are currently rejected by this adapter.

`CodexNativeProgress::Callback` supplies a one-shot `CodexNativeCallback` for `reply`.
It binds identity, native ID and a local observation generation. A late callback
handle cannot answer a later turn even if native reuses an ID. Failed/interrupted
native completion retires outstanding callbacks; successful completion requires none.

Frames are bounded to 4 MiB; requests/callbacks each to 16, writes to 5 seconds.
Partial-read bytes remain owned across future cancellation. Cancelled partial writes
revoke authorization and terminate only the owned child, without replay. EOF, duplicate
known fields or conflicting identities fail closed. Native payloads are handed to
the trusted caller in memory; Debug/errors omit content and credentials. There is no
event queue, dedicated forwarding task, extra gateway process or periodic scanner.

Call `shutdown().await` to revoke, close/drop stdin, wait and reap the owned child;
force termination is bounded. Drop immediately revokes/kills as a fallback, while the
composition owner remains responsible for awaited cleanup. Installed Codex tests now
use this library adapter for same-thread tool continuity and quota fallback. This
still does not enroll the original TUI or complete the production launch gates.
See ADR0284.


## Restricted capability catalog (M09-T03 in progress)

Managed launch requires a `CodexRoutingCatalog` compiled from explicitly verified
profiles for every Responses source in the immutable gateway snapshot. Source
route/config/revision/model identities must match exactly. Profiles must share tested
base instructions and function-tool semantics; names and `/v1/models` are insufficient.
One local `vk-routing-*` alias advertises the smallest context/truncation limits,
common modalities and reasoning efforts. Any source without native reasoning disables
its wire parameters for the alias. This does not disable a provider's internal thinking.

The private fixed `model-catalog.json` attachment is checked for original bytes,
permissions and links before launch. CLI settings pin its path, context, compression
and effort. Startup checks both effective configuration and the unique `model/list`
entry. Unsupported overrides and image requirements fail before native inference.

Codex 0.165.0 ignores catalog parallel-tool/reasoning-summary support flags. For an
authenticated catalog-bound client only, the HTTP boundary removes disabled reasoning
`none` defaults and encrypted-reasoning includes, and limits parallel calls to the
intersection. Explicit unsupported settings fail with `native_capability_mismatch`
before upstream access. Raw history/tool JSON stays unchanged. Catalog clones share
one Arc; no network catalog, refresh task, dependency or extra process is added.
Installed tests verify actual wire values and developer instructions against fake
models. Other modalities, real provider metadata/shared instructions, restoration,
original TUI/Host, Claude and both platforms still require separate acceptance.
See ADR0286.


## Owned stop/resume (M09-T03 in progress)

Catalog-bound connections register at most 32 threads, only after a successful
native thread response agrees with the pinned model/provider/cwd. `start_turn`
rejects unregistered threads, and ordinary `thread/resume` cannot import an external
UUID. Thread open/resume requests explicitly set the current model/provider/cwd;
resume asks for metadata with `excludeTurns: true` while native owns the history.

`connection.shutdown_for_resume().await` consumes and stops the connection, including
on error. It is not a readiness poll. An idle verified launch with known successful
writers yields a one-shot `StoppedCodexSession` only after awaited successful child
exit. The handle retains the original checked home and bounded writer metadata;
it contains no transcript, credentials or client token and cannot be cloned or
serialized. This supports a controlled backend restart while Service stays alive.
That in-memory path does not survive Service restart; durable confirmed stops are described below.

`new_gateway.prepare_codex_resume(stopped, catalog).await?.spawn().await?` verifies
current sources, unchanged instructions/capabilities (including the parallel flag
not represented in native JSON), every exact writer and the retained attachments.
It pins fresh CLI transport settings without overwriting the old home/config/catalog.
Then `request("thread/resume", {"threadId": id})` loads a known stopped thread.
Subsequent routing is forced to that thread's exact prior writer. A caller's
`History::Portable`, strict function binding or quota error cannot migrate it to
another source. Failed/cancelled/rejected histories cannot issue another checkpoint.

Installed tests now cover controlled restart across gateways, restored dynamic tools
and history, actual fallback-writer affinity, strict binding conflict, changed writer
revision, capability/attachment drift and quota without replay. All use fake models.
Opt-in verified cross-source restoration is described below; durable crash recovery,
original TUI/Host and Claude lifecycle enrollment remain separate work. No new background task, process,
per-turn file, history copy or dependency is introduced by the checkpoint metadata.
See ADR0287.


## Verified cross-source resume (M09-T03 in progress)

`prepare_codex_replay_resume(stopped, catalog)` explicitly enables routing across
sources after a controlled stop. The default `prepare_codex_resume` remains pinned
to the previous writer. Every retained thread must have a witness from the last
complete authenticated exchange and a verified successful native turn. The old
sources and the unchanged capability/instruction catalog must still validate.

A witness contains only SHA-256 chains, item count and a tool-definition hash; it
is never serialized or logged. It supports known text messages and closed function
tool chains, at most 8192 input/output items. Unknown fields/items, duplicate call
IDs/results, opaque reasoning, references and other modalities cannot be certified.
The existing backpressured stream observes at most 64 KiB per SSE event. It requires
matching completed output items, successful response completion and normal EOF;
unprovable later exchanges clear earlier witnesses. No transcript cache, background
worker, dependency, history copy or per-turn file is added. Parsing/hashing still
costs CPU; production RSS, latency and installation size remain unmeasured.

After explicit replay resume, every request must retain the proved semantic history
prefix and exact tool definitions before any upstream attempt. Missing, edited or
reordered items and changed tools return `native_history_mismatch` with zero upstream
requests. Source selection/function binding and quota fallback are allowed only
before commit; the tool continuation stays on the committed writer. A subsequent
unprovable exchange removes cross-source eligibility. Default writer-only recovery
remains available for a successfully completed history.

Installed Codex 0.165.0 tests cover actual restored tool history across two local
sources with independent fake credentials, quota fallback, and zero outbound attempts
after deleting/editing a synthetic rollout message or changing its dynamic tool.
These are synthetic upstreams; they do not expand the earlier real GPT/DeepSeek
relay-specific results or establish arbitrary provider compatibility. See
ADR0288.


## Durable confirmed stops (M09-T03 in progress)

An awaited `StoppedCodexSession` can be consumed with `persist(&database)`. The
internal storage repository retains one versioned record per home (1024 homes,
32 KiB per record, 32 threads). It stores only operation/generation UUIDs, home,
context and catalog digests, exact thread/writer metadata and ready/claimed state.
It never stores transcripts, paths, config bodies, credentials, authorization tokens,
permissions, automation intent or replay witnesses. The existing SQLite settings
and FULL/WAL durability are reused; no new table, dependency or worker is added.

Trusted composition explicitly supplies the private files root and original launch
context to `gateway.claim_codex_checkpoint(&database, &files, spec)`. This synchronous
bounded file/database work must run outside shared async state locks. It checks the
registered operation's original private home/bytes, context, catalog and exact sources,
then atomically changes ready to claimed **before** constructing a spawn capability.
The result can enter the existing verified `prepare_codex_resume` path. Nothing is
inferred from rollout discovery, a bare UUID or model name. Reconstructed histories
start pinned to their last writer with no cross-source proof.

A claim is never automatically undone: restart after claim, failed spawn or lost
confirmation cannot launch a second backend. A reconstructed handle cannot republish
the checkpoint directly; only another awaited successful stop retains permission to
publish a fresh generation matching that claim. Stale/concurrent claims and failed
SQLite writes grant nothing and cannot clear an old barrier. Database damage or
capacity exhaustion fails explicitly rather than evicting safety metadata.

Tests include database reopen, concurrent owners, a separate test process exiting
without SQLite/Rust destructors after claim, write failures, metadata/file/context/
source drift and actual native same-thread tool continuity after gateway/database
reopen. They are not full Service-process/TUI crash recovery: a live interrupted turn
cannot publish a ready checkpoint, existing engines are not rediscovered or killed,
and unknown input is never replayed. Product startup and UI remain disabled. See
ADR0289.
