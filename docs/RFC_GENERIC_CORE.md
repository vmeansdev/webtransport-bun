# RFC: Generic Rust core with a C ABI and UniFFI bindings

Status: **phases 0 to 5 built, the stable header waits for the maintainer's sign-off** (2026-12-23).
Maintainer decisions: start before 1.0.0, ship 1.0.0 on the generic core with a stable C ABI, and
cover every feature in that ABI.
Baseline: `4150284d` (tip of `codex/10k-recovery`), branch `feature/core-generic-ffi`.

## 1. Goal

One Rust WebTransport client and server that any language with an FFI can use, with the
Bun/Node/Deno package as one consumer among several.

Done means:

1. `webtransport-core` builds with no N-API crate in its dependency tree.
2. The published TypeScript API, its error codes and its performance are unchanged.
3. 1.0.0 ships a stable C ABI that covers every feature of the native engine.
4. A C program, a Swift app and a Python program can each run a client and a server, and all
   pass the same conformance scenarios. C is part of 1.0.0; Swift and Python follow it.

Non-goals:

- Rewriting the transport, or merging `crates/wasm` into the core.
- Moving the W3C facade, Node streams or Web Streams into Rust. Each language keeps its own
  idiomatic stream types.
- Shipping every language at once (§8).
- Publishing the core to crates.io. The vendored forks have to be resolved first.

## 2. Where the code stands

`crates/native` has about 33.3k non-test lines in 183 files:

| Coupling | Files | Lines |
|---|---|---|
| No N-API reference | 117 | ~20.4k |
| Only `napi::Error` / `napi::Result` | 24 | ~4.6k |
| Only `#[napi]` attributes on plain functions and structs | 9 | ~2.0k |
| JS runtime types | 33 | ~6.3k |

Only about 4k lines can move today without dragging N-API along, because the rest reaches it
through a few hubs:

- `error.rs`: `WtResult<T>` is `Result<T, napi::Error>`.
- `session_registry.rs`, `server_accept/`: queues carry the N-API stream classes.
- `metrics.rs`: the snapshots are `#[napi(object)]` structs.
- `client/session_handle.rs`: the client session and its JS class are one struct.

The stream handles are partly separated already: `BidiStreamCore`, `UniSendCore` and
`UniRecvCore` hold the state behind an `Arc`.

Tooling pins 140 distinct `crates/native/src` paths: coverage floors, mutation cases, structure
checks and CodeQL findings. 98 files contain `cfg(test)`. Both shape the plan below.

## 3. Decisions

| # | Decision | Reason |
|---|---|---|
| D1 | **Decouple in place first, then move files once.** | Moving modules piecemeal is blocked by the hubs above, and every move breaks path-pinned gates. Decoupling in place keeps all gates valid while behaviour can change. |
| D2 | N-API calls the Rust core directly, not through the C ABI. | Keeps batching, the promise-settling rules and the current buffer path. |
| D3 | UniFFI and the C ABI are siblings over the core. Neither wraps the other. | UniFFI generates its own boundary from Rust. |
| D4 | The C ABI is pull-only: bounded completion queues, no payload callbacks. | Architecture invariant 3, and foreign runtimes dislike callbacks on unknown threads. |
| D5 | C handles are generation-checked `uint64_t` values, not pointers. | A late finalizer in a garbage-collected language gets `INVALID_HANDLE`, not a use-after-free. |
| D6 | Configuration is typed. JSON parsing stays in the N-API adapter. | Removes the silent fallbacks in §6.1 for every other caller. |
| D7 | Every feature is in the first ABI, in two headers: stable and experimental. | The C promise matches the one `docs/SPEC.md` makes for the same feature in TypeScript. See §5.7. |
| D8 | 1.0.0 waits for phases 0–6. UniFFI wrappers come after it as `0.x`. | The ABI is the part that cannot change later, so it gets the release gates. |
| D9 | The C headers carry Safe C annotations, and Safe C checks our C code in CI. It never builds what we ship. | It finds ownership and bounds mistakes that a C compiler accepts, and other compilers see plain C. See §5.8. |
| D10 | Local Rust builds use Forge. Released binaries, sanitizers, coverage and fuzzing stay on LLVM. | Forge builds faster, but it has no sanitizers and its Windows support is experimental. See `docs/AGENT_WORKFLOW.md`. |

## 4. Target structure

```text
crates/core      webtransport-core     rlib; sessions, streams, limits, TLS, pooling, metrics
crates/native    native                cdylib; N-API classes, promises, payload buffers, env teardown
crates/ffi       webtransport-ffi      cdylib + staticlib; C ABI, generated header
crates/uniffi    webtransport-uniffi   cdylib + staticlib; Swift, Kotlin, Python
```

Dependency rules, enforced by a check script:

- `core` depends on none of the other three, and never on `napi`, `napi-derive` or `uniffi`.
- Adapters use only `core`'s public API. Diagnostics that need more go through a
  `#[doc(hidden)] internals` module behind a cargo feature.
- The global allocator is declared only in final artifacts, never in `core`.
- `core` does not read environment variables, write to stderr or abort the process. Adapters
  pass in tuning values and a log sink.

### 4.1 Core objects

- **`Engine`** owns the server and client runtimes and everything that is process-global today
  but belongs to one user of the library: session registry, connection pool, ticket vaults,
  tracked tasks and closing connections. `Engine::shutdown` leaves no task, socket or waiter.
- **`Server`, `IncomingRequest`, `Session`, `SendStream`, `RecvStream`, `BidiStream`**: owned
  Rust types. The shared state stays behind an `Arc`. The owner's `Drop` keeps today's meaning,
  "the application let go of this stream".
- **`WtError { code, stream_code, session_close, detail }`**: callers never parse `detail`.
- **`EventSink`** receives log events. Session events are pulled with `accept` and `closed`.

The N-API adapter uses one process-wide `Engine`, so the current two-runtime contract
(`wt-server` with 2 workers, `wt-client` with 1) is unchanged.

Every `static` is one of three kinds:

| Kind | State | Why |
|---|---|---|
| Engine | Server and client runtimes; session registry; tracked-task aborts; stream bridges; async-operation counts; client pool and its counters; closing connections; shared TLS cache; ticket vaults; rate-limit tables and their sweeper; the permits for deferred read bridges | One user's servers and clients must not see, exhaust or outlive another's |
| Process | Id counters and seeds, server ids included | Ids stay unique across engines, so state keyed by id cannot collide |
| Process | Platform roots, time origins, panic verbosity, log throttles, allocator | One per process by nature |
| Process | Egress pacer, reflector sender, UDP send batching, and their configuration, threads and counters | Each paces or batches for the whole host. Reflector rules and priority marks are keyed by server id, so engines stay apart |
| Process | Diagnostics: live handle and batcher gauges, discard and send-path probes, sink counters | They report on the process and decide nothing |
| Process | Read groups, BPF steering maps | Group ids are process-unique; maps belong to the kernel |
| Adapter | The process's one `Engine`, client handle registry, environment teardown lists, sink buffer references, payload delivery mode, callback failure counts | They exist only because of JavaScript |

The core reads no environment variable and writes to no stream itself. Its host installs a
`ProcessConfig` once, before anything else: a lookup for the unsupported `WEBTRANSPORT_*` tuning
knobs, and a writer for reports nobody else hears. The addon installs one as it is loaded. Without
one, every knob is unset and nothing is written. A runtime that cannot start is an `E_INTERNAL`
refusal, not an abort.

### 4.2 Execution rule for datagrams

Datagram operations must not be spawned onto the server or client runtime for each call.
`docs/ARCHITECTURE.md` ("Datagram delivery must not hop between runtimes") records why: tasks
spawned from outside landed in Tokio's injection queue and delivery fell to about 5,000/s.

C callers always arrive from outside, so this applies to every new adapter:

- Core datagram operations are futures that spawn nothing and need only a Tokio timer context.
- N-API keeps polling them on its own runtime.
- The C and UniFFI layers poll each operation once on the calling thread, inside a separate
  current-thread runtime's context, and hand it to that runtime only if it has to wait. A
  runtime of its own is not enough: every hand-over costs about 4 µs.
- Synchronous `try_` and batch calls complete on the calling thread when no waiting is needed.

Measured in step 5.1 on an M1 Max over loopback, 64-byte datagrams, whole-process CPU with both
endpoints included, median of six runs. Machine load was 4–14, so only differences of this size
count:

| One operation per datagram | Send k/s | µs each | Receive k/s, one pending | µs each |
|---|---|---|---|---|
| Spawned on the engine's runtime | 57 | 48.8 | 53 | 54.0 |
| Spawned on a separate runtime | 435 | 5.5 | 68 | 45.9 |
| **Polled in the call first** | **632** | **4.0** | **929** | **3.4** |
| Synchronous batch of 32 | 930 | 3.2 | 956 | 3.1 |
| Rust, no C layer | 948 | 2.9 | 882 | 3.0 |

Polling waiting operations from `wt_cq_wait` was cheaper still, but an application that stops
waiting then holds up engine shutdown, so it was rejected.

## 5. C ABI contract

The headers in `crates/ffi/include` are the reference, and `docs/C_API.md` is the guide. This section
records the rules they follow. `bun scripts/check-c-abi.ts --freeze` records the baseline that later
changes are held to; it runs once the maintainer has signed the header off.

### 5.1 Calls and versions

- A function returns a `wt_status`, or the buffer it gives and a nullable `wt_error` to say why there is
  none. None unwinds: a panic is caught and becomes `WT_E_INTERNAL`.
- Every function may be called from any thread. Only `wt_cq_wait` blocks.
- Config structs start with `struct_size` and are filled by a `_init` function, so fields can be
  added without breaking old callers. `wt_abi_version()` reports major and minor.
- Strings are pointer plus length, UTF-8. Input memory is borrowed only for the call.
- Unknown enum values, bad UTF-8 and out-of-range numbers are refused, never defaulted.

### 5.2 Operations and completions

```c
wt_status wt_cq_new(wt_engine engine, uint32_t capacity, wt_wake_fn wake, void *context, wt_cq *out);
wt_status wt_stream_read(wt_stream s, wt_cq q, uint32_t max_bytes, uint64_t user_data, wt_op *out);
int32_t   wt_cq_wait(wt_cq q, wt_completion *out, size_t completion_size, uint32_t max, int32_t timeout_ms);
wt_status wt_op_cancel(wt_cq q, wt_op op);
```

- `wt_cq_wait` returns how many it wrote, at most 64 a call, or a negative status:
  `-WT_E_QUEUE_CLOSED` once the queue is closed and empty.
- The end of a stream is `WT_RESULT_END` and the end of a session is `WT_RESULT_CLOSED`, both with
  `WT_OK`: neither is a failure.

- The reserved slot is the operation. A `wt_op` is a value: slot index and generation. There is
  nothing to free, and cancelling one that is over does nothing.

- Submitting reserves a slot in the queue. If the queue is full the submit fails at once with
  `WT_E_QUEUE_FULL`, so an accepted operation always has room to complete.
- Every accepted operation completes **exactly once**: result, error or `WT_E_CANCELLED`.
  Closing a session, server or engine completes everything pending on it.
- Cancelling races with completion. The caller gets one of the two, never both or neither.
- Cancelling a partly sent write resets the stream, because a truncated write must not look
  complete to the peer.
- An optional wake function tells an event loop that the queue has entries. It carries no data
  and must not block. It is called when the queue goes from empty to not empty, so the caller
  drains until `wt_cq_wait(…, 0)` returns 0. It can run on the submitting thread, inside the
  submit, so it must not call back into the library or take a lock held around a submit.
- Closing a queue refuses new operations and cancels the pending ones. A result nobody collects
  owns what it carries, so dropping it closes the session or frees the buffer.
- `try_` calls are the fast path for datagrams. After `WT_E_WOULD_BLOCK`, submit one operation
  and wait for it: many parked single sends cost a wake each.

### 5.3 Buffers and memory

- Reads return a `wt_buf` that the caller releases. It keeps its receive-budget reservation
  until then, so a caller that hoards buffers slows its peer instead of growing memory.
- `max_bytes` of a stream read is exact. What the transport had beyond it waits for the next read.
- A buffer is an owned pointer. Everything else is a 64-bit handle with a generation, so a stale one
  is refused instead of reaching something new.
- Writes copy during the call. A stream accepts one write at a time; a second submit returns
  `WT_E_BUSY`. Without this, unfinished writes could hold unbounded copies.
- A datagram batch is received as one `wt_buf` with several items, each the transport's own
  bytes, and sent as an array of pointer and length. Neither side copies into one block first.

### 5.4 Server requests

`wt_server_accept` completes with a request that exposes path, authority, origin, headers and
peer address, before the session is accepted. The caller accepts it or rejects it with
403, 404 or 429, the refusals the vendored fork offers today.

- Rate limits and session caps run before the application sees the request.
- An undecided request holds its `maxHandshakesInFlight` slot and is refused when the
  handshake deadline passes.
- A request that is freed undecided is refused with 403, and one still undecided when its
  server closes is closed with 3993.
- A 0-RTT request is shown only once its handshake confirms, unless the server allows early
  sessions; then the request says it may be a replay.
- A peer that leaves while its request is undecided keeps the slot until the deadline: the
  fork's request does not report a lost connection.
- N-API accepts automatically, as it does today. Exposing this in TypeScript is a separate change.

### 5.5 Errors

```c
typedef struct wt_error {
  wt_status code;          /* stable; one value per E_* code */
  uint32_t flags;          /* which optional fields are set */
  uint32_t stream_code;    /* the peer's RESET or STOP_SENDING code */
  uint32_t session_code;   /* session close code */
  uint32_t reserved[4];
  char     detail[256];    /* for logs only */
} wt_error;
```

It is embedded in `wt_completion`, so its size never changes; the reserved fields are the room to grow.
Numbers below 64 are the `E_*` codes. From 64 on they are the library's own: would block, busy,
cancelled, invalid handle, queue closed, and the experimental features'.

The number for each code is assigned once and never reused.

### 5.6 TLS

- A server without a certificate is an error. A self-signed development certificate needs an
  explicit option.
- Client trust is one of: platform, CA bundle, pinned hashes, or insecure. Setting two is refused. A CA
  bundle adds to the platform's authorities, as in the npm package.
- iOS and Android need a platform verifier. `rustls-native-certs` has no code for iOS, so
  platform trust cannot be assumed to work there today.

### 5.7 Scope of the 1.0.0 ABI

Everything the native engine does, in one library with two headers:

| Header | Promise | Features |
|---|---|---|
| `webtransport.h` | Stable: no breaking change within major version 1 | Engine, client, server, request accept/reject, datagrams and batches, datagram mirror, streams, close and drain, limits, rate limits, certificates, SNI and rotation, pinning, pooling, congestion control, 0-RTT and ticket vaults, QUIC-LB, reuse-port and steering, statistics, Prometheus text, logging |
| `webtransport_experimental.h` | May change in a minor version | Stream sink, egress pacer and paced mirror, datagram reflector, UDP send batching, send-path diagnostics |

The second group is marked experimental, internal or unsupported today. Calling it stable in C
while it is experimental in TypeScript would freeze a design that is still moving. A feature moves
to the stable header when its TypeScript status changes.

Features that need more than a direct mapping:

- **Stream sink.** The library allocates the ring and frees it only after the producer has
  stopped. Callers never pass in ring memory, which removes the unsafe contract the
  `SharedArrayBuffer` path relies on. C gets read and wait functions, not the raw layout.
- **0-RTT.** Off by default on both sides. A request that arrived as early data is marked as
  replayable, and sessions are held until the handshake confirms unless the server opts out.
  Vaults belong to an engine and are not durable, as today.
- **Reuse-port and steering.** Unsupported platforms return `WT_E_UNSUPPORTED_ARGUMENT`. The
  symbols exist everywhere, so one header serves all platforms.
- **Pacer, reflector and send batching.** Each runs one thread for the whole process, shared by
  every engine (§4.1). The header documents that.

### 5.8 Safe C

[Safe C](https://safe-c-project.github.io/docs/install/) is a Clang fork that checks ownership,
bounds and null handling at compile time. A trial on 2026-12-22 used v0.5.26 and a four-function
sample of this ABI:

- It rejected a leaked `wt_buffer`, a use after free and a length larger than the array.
- The same header compiled without warnings as C99, C11 and C++17 with Apple Clang.
- Linking failed. Safe C expects checked symbols on the other side, and a Rust library has none.
- `_Owned_by`, which its documentation describes, does not exist in that release.

The rules that follow from this:

- Annotations go through our own macros (`WT_OWNED`, `WT_NULLABLE`, `WT_NOESCAPE`,
  `WT_COUNTED_BY`, `WT_LENT`, `WT_TAKE`), which are empty for other compilers. Redefining Safe C's own names is an
  error in Safe C, and `__counted_by` clashes with Apple's SDK.
- CI runs `safecc -fsyntax-only` on the headers and the C examples (`scripts/check-safe-c.ts`).
  The conformance program is left out: it releases twice and passes null on purpose.
  The shipped library and the test binaries are built with ordinary compilers.
- Files that must fail are part of the check: one leak, one use after free, one overrun.
- The version and the archive's SHA-256 are pinned. Safe C is alpha and releases often break
  source, so an upgrade is its own change.
- AddressSanitizer and ThreadSanitizer stay. Safe C cannot see into the Rust side.

It does nothing for UniFFI. Its generated Swift, Kotlin and Python code calls UniFFI's own
low-level interface, not these headers.

## 6. Behaviour that has to change or move

### 6.1 Fail closed

Each gets a failing test first. TypeScript already refuses most of these inputs, so its public
behaviour stays the same.

| Today, for a direct caller | After |
|---|---|
| Empty certificate and key: serves a self-signed certificate (`server_napi/init.rs`) | Refused unless explicitly requested. The TS adapter requests it where it allows it now. |
| Malformed server options JSON becomes defaults (`options_json/server.rs`) | `E_INVALID_ARGUMENT` |
| Port above 65535 is clamped | `E_INVALID_ARGUMENT` |
| Non-array `serverCertificateHashes` falls back to platform trust (`client/tls_pinning.rs`) | `E_INVALID_ARGUMENT` |
| Wrong-typed booleans read as absent | `E_INVALID_ARGUMENT` |
| Wrong-typed `tls`, `tls.caPem`, `tls.serverName` or `egressPacer` read as absent | `E_INVALID_ARGUMENT` |

### 6.2 Rules moving from TypeScript to the core

| Rule | Today | In the core |
|---|---|---|
| Error decoding | `native/error-helpers.ts` parses message text | `WtError` fields; TS maps codes to classes |
| Waiting to open a stream | `native/streams/stream-open.ts` polls every 2–64 ms after matching message text | `open(wait_until)` with one deadline, woken by local capacity; peer credit waits in Rust |
| Streams when a session ends | `session-streams.ts`, `stream-bidi.ts` | Writes fail, buffered reads drain, then the handle is released |
| FIN or reset on early close | `stream-send.ts` | Closing with unsent data resets |
| Late connect and close-before-connect | `client-connect.ts` | A dropped or cancelled connect closes the session it produced |
| Server close | `server-close.ts`, `server-dispatcher.ts` | Repeated close calls share one result; late sessions close with 3993 |
| Prometheus text | `native/server/prometheus.ts` | Optional function over the snapshot. The TypeScript formatter stays: it also renders WASM snapshots on hosts with no addon |

Staying in TypeScript: the W3C facade, the idle-stream warning and the `sendOrder` scheduler.
The warning depends on whether the application is waiting on a JS stream. The scheduler orders writes
made in one JS turn and is not transport priority. Real priority would use the fork's
`set_priority`, and is a separate feature.

`packages/webtransport/src/shared/` also serves the WASM backend. A rule leaves that directory
only when the WASM side no longer imports it; otherwise only the native path changes.

## 7. Phases

Rules for every phase:

- A step touches at most five files and is one commit. The single exception is step 3.2.
- A phase ends green on the gates in §9 and lands as its own PR into `development`.
- No 1.0.0 candidate is frozen until phase 6. Release fixes found meanwhile land first and are
  merged into this work, not the other way round.
- Until phase 4, the typings `napi-derive` emits, the addon's runtime exports and error strings stay byte-identical. The committed `index.d.ts` is empty, so compare the emitted definitions: run `cargo check -p native` with `TYPE_DEF_TMP_PATH` set to a new file, once at the base commit and once at the step.
- Test first where behaviour changes. Never delete a test to make a move pass.

### Phase 0: Preconditions and baseline

| Step | Work |
|---|---|
| 0.1 | Land `codex/10k-recovery` on `development` by PR, then rebase this branch onto it. Phase 1 may start before that merge, but no phase PR opens until it is done. |
| 0.2 | Mark 1.0.0 as held in `docs/RELEASE_1.0_STATUS.md`, and list the other branches that touch `crates/native` with a decision for each: land first or rebase later. |
| 0.3 | Record the baseline: emitted typings, `Object.keys()` of the loaded addon, test counts, floored lines and `bench:regress` results. |
| 0.4 | Remove dead code from the files phase 1 touches. Separate commit. |
| 0.5 | Add a core boundary rule to `scripts/check-structure.ts`, with a list of every file that references N-API (`scripts/checks/structure/napi-files.json`). It fails on a new entry, and on one that is no longer needed. |

Exit: baseline recorded, boundary check green in CI.

Baseline at `4150284d` on macOS arm64, Rust 1.100.1:

| Item | Value |
|---|---|
| Emitted typings | 56 definitions from `TYPE_DEF_TMP_PATH` at `4150284d`; the committed `index.d.ts` is empty |
| Addon runtime exports | 27 |
| `cargo test --workspace` | 1,316 passed, 0 failed, 0 ignored |
| Production files that reference N-API | 66 |
| Compiler dead-code warnings | none, so 0.4 has nothing to remove |
| `bench:regress` | not recorded: `tools/bench/approved-baselines.json` has status `blocked`. Phase 3 compares the old and new addon side by side instead |

No other branch has unmerged work in `crates/native`. `audit/2026-11-21` differs, but only by two merge
commits, so nothing has to land first.

### Phase 1: Decouple in place

No files change crate. The allowlist shrinks from 66 files to the adapter files.

| Step | Work |
|---|---|
| 1.1 | **Errors.** `WtResult` returns `WtError`. Conversion to `napi::Error` happens only in adapter files. A table test pins every code to its string. |
| 1.2 | Convert the 24 error-only files, five at a time. |
| 1.3 | **Metrics.** Plain snapshot structs in the core, `#[napi(object)]` mirrors in the adapter. |
| 1.4 | **Config.** Typed `ServerConfig` and `ClientConfig` with one `validate()`. JSON parsing moves to the adapter. Includes §6.1. |
| 1.5 | **Payloads.** Core reads return `Bytes` and a core chunk type. `PayloadBuffer` is built only in the adapter, with no added copy. |
| 1.6 | **Streams.** Add owner types around the three existing cores and move the `Drop` rules to them. The registry and accept loops carry owners. The N-API classes wrap an owner. |
| 1.7 | **Client session.** Split `ClientSessionHandle` into a core `ClientSession` and an N-API class. Connect returns a session and the adapter does the callbacks and registry. |
| 1.8 | **Events.** The core sends to a sink trait. The threadsafe-function batcher, `tsfn_slot`, `promise_napi` and `env_teardown` are adapter-only. |

Order matters: 1.1 before everything, 1.5 before 1.6, 1.6 before 1.7.

Exit: only adapter files on the allowlist. A 2-hour soak on the dedicated Linux runner after 1.8.

### Phase 2: Engine ownership

| Step | Work |
|---|---|
| 2.1 | Classify every `static` (§4.1), including the pacer, reflector and send-batch threads. Reviewed before 2.2. |
| 2.2 | Introduce `Engine` with the two runtimes. The adapter holds one process-wide instance. |
| 2.3 | Move engine state into it, one group per commit: registry and tracked tasks, pool and closing connections, vaults and shared TLS cache, rate-limit tables. |
| 2.4 | Replace environment reads, stderr writes and the abort on runtime failure with config, the log sink and an error. The adapter reads the variables and keeps their documented effect. |
| 2.5 | `Engine::shutdown`, with tests that create and destroy engines repeatedly and count tasks, sockets and waiters. |

Exit: two engines in one process are isolated, and destroying one leaves nothing behind.

### Phase 3: Move into `crates/core`

| Step | Work |
|---|---|
| 3.1 | Replace the `cfg(test)` seams that adapter tests rely on with a `test-seams` cargo feature. `cfg(test)` is off in a dependency, so those tests would otherwise silently use production paths. CI builds the shipped artifact without the feature and checks that. |
| 3.2 | Create the crate and move the files with one script: `git mv` plus path updates in coverage floors, mutation cases, structure checks, lints and CodeQL findings. No other edits in this commit. |
| 3.3 | Tighten visibility. The adapter-facing API stays unpublished; what `crates/ffi` exposes is documented as phase 5 freezes it. |
| 3.4 | Extend the boundary check to `cargo tree`: N-API must be absent from the core. |

The crate split can stop inlining on hot paths. If `bench:regress` shows it, enable thin LTO for
the release profile before touching code. Linux arm64 already uses fat LTO.

No other PR that touches `crates/native` merges between 3.1 and 3.4.

Exit: all gates green and floored line count not lower than the baseline. A 24-hour soak runs here to
find problems early; the release soaks in phase 6 are separate.

### Phase 4: Move shared rules into the core

| Step | Work |
|---|---|
| 4.1 | Stream open with a deadline. |
| 4.2 | Session-end and FIN/reset rules. |
| 4.3 | Cancel-safe connect, and shared server close. |
| 4.4 | Request metadata and accept/reject (§5.4), automatic in N-API. |
| 4.5 | Prometheus text in the core. The TypeScript formatter stays (§6.2) and a parity test holds the two to the same bytes. |
| 4.6 | Delete the replaced TypeScript, including text matching in `error-helpers.ts`. |

Each step adds core tests, switches the TypeScript caller, and only then removes the old code.

Exit: native TypeScript reads no Rust message text to make a decision, and the public API is unchanged.

### Phase 5: C ABI

| Step | Work |
|---|---|
| 5.1 | **Done.** Spike, thrown away after. Completion queue plus datagrams only, measured against a pure-Rust client on the same machine. It decided §5.2 and §4.2. |
| 5.2 | **Done.** Handle table, engine, errors, config structs. |
| 5.3 | **Done.** Completion queue with exactly-once, cancel and shutdown tests, including a loom or shuttle model of cancel against complete. |
| 5.4 | **Done.** Client: connect, datagrams, streams, close. |
| 5.5 | **Done.** Server: listen, accept/reject, rotation, drain. |
| 5.6 | **Done.** Deployment: SNI, QUIC-LB, reuse-port, steering, pooling. |
| 5.7 | **Done.** 0-RTT and ticket vaults. Datagram mirror. |
| 5.8 | **Done.** Experimental header: sink, pacer and paced mirror, reflector, send batching, diagnostics. |
| 5.9 | **Done.** Generated headers committed, with a CI check that they are current, an ABI diff check and the Safe C check (§5.8). |
| 5.10 | **Done.** C conformance program (§9), run under AddressSanitizer and ThreadSanitizer on Linux. |
| 5.11 | **Done.** **Freeze review.** Small Swift and Python programs use the C headers directly: async loop integration, garbage-collected handles, cancellation. Problems they find are fixed before the freeze, not after. |

What the freeze review found, all fixed before the freeze:

- Annotations were empty under Safe C itself, so its check proved nothing.
- A stream read could return more than its limit.
- The client pool's counters had no C function. The coverage table found it.
- A URL that is not `https` was reported as an internal error.
- `keep_alive_interval_ms = 0` on a server pinged without a pause instead of never. Only the N-API
  adapter knew that 0 means off; the core knows it now.
- A client whose 0-RTT was refused was told that it was used. `WT_ZERO_RTT_REFUSED` says so.
- The reader of an experimental sink could return the marker where the ring wraps as a record, when the
  marker came between its two looks. A thread test now holds it to that. The npm package has its own
  reader.

Left out on purpose, because it can be added later without a break: a stream does not tell that its
peer stopped it until the next write. The npm package behaves the same.

Every public native option is matched to a C function or field by a coverage table that CI checks,
so "everything" stays true as options are added.

Exit: C client and server pass every scenario against each other and against the Bun package, the
coverage table has no gaps, and the maintainer signs off the stable header.

### Phase 6: Release 1.0.0

| Step | Work |
|---|---|
| 6.1 | **Done.** `scripts/package-c-library.ts` also builds and runs the example against each archive. Windows has only its CI job so far. C archives with both headers, dynamic and static libraries, pkg-config and CMake files for macOS, Linux and Windows, built by the existing prebuild matrix. |
| 6.2 | **Done.** Add required release claims for the C ABI to `docs/release-claims.json`: conformance, sanitizers, ABI baseline, C artifacts. Update `docs/SPEC.md`, `docs/ARCHITECTURE.md`, `SECURITY.md` and `docs/CI.md`. |
| 6.3 | **Done.** `scripts/fuzz-c-api.ts`, daily in `fuzz.yml`. It found that a `wt_error` was left as it was by calls that worked; they fill it in now. C fuzz target for config parsing, handles and call order. |
| 6.4 | Freeze a new candidate and produce all release evidence at it, including the full 24-hour and 72-hour soaks and the independent review. Evidence from earlier candidates does not count. |
| 6.5 | Tag and publish npm and C artifacts from the same commit. |

Exit: `v1.0.0` with a stable C ABI.

### Phase 7: UniFFI and the first wrappers

Starts after the freeze review and does not block 1.0.0.

| Step | Work |
|---|---|
| 7.1 | **Done.** Receives go through UniFFI; "What the spike found" below has the numbers. **Spike.** Swift and Python: async calls, timer context, receive batches. Decides whether receives go through UniFFI or the C ABI. |
| 7.2 | **Done.** `crates/uniffi`. Every wait is an `Operation` object with `cancel()`. Export the core API. Every waiting call takes a deadline or a cancel token, because UniFFI has no built-in cancellation. |
| 7.3 | **Done.** `bindings/swift`. Swift package: `AsyncSequence` for incoming data, task cancellation mapped to cancel. |
| 7.4 | **Done.** `bindings/python`. Python package: `asyncio`, async iterators, wheels. |
| 7.5 | **Done**, except on a physical device. The simulator tests cover a real chain, a pinned certificate and own authorities. Platform trust on iOS, tested with a real certificate chain and with a pinned one. |
| 7.6 | **Done.** `.github/workflows/bindings.yml`, on its own tags `bindings-v0.x.y`. It has not run yet: only a push starts it. XCFramework and wheels through the release pipeline, versioned as `0.x`. |

Exit: both wrappers pass the conformance scenarios, and the Swift client works on a simulator
and one physical device.

Python runs every scenario of section 9 that it exposes. Swift runs those for sessions, streams,
datagrams, requests and trust; limits, server names, idle ends and QUIC-LB go through the same
crate and are tested from Python. Neither package has sinks or the other experimental features.
Reuse-port and steering are tested from C.

**What the spike found.**

- UniFFI turns a result into the foreign language's value as soon as it is ready. A Python or
  Kotlin caller that is cancelled at that moment loses it: bytes of a stream, or a session that
  then stays open. Swift does not cancel the Rust side at all. So no exported call that waits
  returns its result from an async function. It returns an `Operation` at once. The caller waits
  for it, then takes the result, and cancels it when its own task is cancelled. A result that
  nobody took goes to the next operation of its kind.
- Timers need a Tokio context, so the operations run on a runtime of the engine's own.
- Receives in batches are fast enough through UniFFI. On an M-series Mac over loopback, Python
  got 46,676 datagrams a second from a sender in another process, all that it sent, and
  136 MB/s on one stream. Swift got 30,659 datagrams a second, all that were sent, and
  109 MB/s, with both ends in one process. The C ABI stays for languages without UniFFI.

## 8. Languages

| Language | Route | When |
|---|---|---|
| C, C++ | C ABI | 1.0.0 (phase 6) |
| Swift, Python | UniFFI | After 1.0.0 (phase 7) |
| Kotlin on Android | UniFFI | Next: needs NDK builds, an AAR and platform trust |
| Java, C# | Trial of the third-party UniFFI generators, otherwise the C ABI | After Kotlin |
| OCaml, Go, others | C ABI | On demand |

## 9. Gates

Every PR:

- `bun run typecheck`, `bun test packages/`, `bun run test:scripts`, `bun run test:wasm`
- `cargo test --workspace`, `cargo clippy --workspace -- -D clippy::all`
- `bun run check:rust`, `scripts/check-structure.ts` (includes the core boundary),
  `scripts/check-doc-truth.ts`, `scripts/check-tracked-hygiene.sh`
- API baseline from 0.3 unchanged, except where the phase says otherwise

Every phase:

- `bun run bench:regress` against the 0.3 baseline, for datagrams, streams and handshakes
- mutation suite, coverage floors, and the Node, Deno and Bun runtime matrices
- soaks only on the dedicated Linux runner. macOS memory readings are not evidence.

Conformance scenarios, one manifest shared by C, Swift and Python: connect with platform trust,
CA and pin; refused certificate; 403, 404 and 429; datagram echo and oversize; stream echo at
0 bytes, 1 byte and 64 MiB; FIN, RESET and STOP codes both ways; slow reader stays within budget;
SNI selection and rotation; 0-RTT accepted, rejected and marked replayable; mirror to many sessions;
QUIC-LB identifiers decode; reuse-port on Linux; sink overflow in both modes; cancel for each operation; close with operations
pending; server drain; idle timeout; engine create and destroy 100 times.

## 10. Risks

| Risk | Handling |
|---|---|
| Shutdown order breaks when callbacks and env teardown leave the core | 1.8 lands alone; the existing worker-teardown tests must pass in Node, Deno and Bun |
| `server.close()` hangs or returns early, because it counts pending N-API promises | The core exposes an operation guard and each adapter holds one per pending operation |
| Dropping an undelivered stream behaves differently once owners replace classes | Port the `Drop` tests to the owner types before changing the registry |
| Tests pass on production paths by accident after the move | Step 3.1, plus one test per seam that fails when the seam is inactive |
| Datagram throughput collapses in new adapters | §4.2, measured in 5.1 before the ABI is frozen |
| The two binding layers drift apart | No behaviour in either; one scenario manifest |
| 1.0.0 waits for the whole refactor | Accepted by the maintainer. Channels keep publishing canary and nightly builds from `development` after each phase |
| Existing 1.0.0 evidence becomes invalid | Expected. All of it is produced again at the phase 6 candidate |
| A mistake in the stable header lasts for all of 1.x | Spike 5.1, freeze review 5.11, extensible structs, experimental header |
| Release fixes and this refactor collide in `crates/native` | Step 0.2, a rebase at every phase boundary, and the merge freeze in phase 3 |
| Safe C or Forge changes or stops being maintained | Both are pinned and neither builds what ships. Removing Safe C leaves empty macros; removing Forge means using `cargo` |
| Two Rust static libraries in one app clash | Ship dynamic frameworks by default |

Each phase can be reverted on its own. If the C ABI is not ready, the fallback is to release
1.0.0 after phase 4 with the TypeScript package only and add the ABI in 1.1.0.

## 11. Decisions for the maintainer

| # | Question | Answer |
|---|---|---|
| Q1 | Start before 1.0.0 ships? | **Yes, decided.** 1.0.0 ships after phase 6 |
| Q2 | What goes in the first C ABI? | **Everything, decided.** Proposed: experimental features in their own header (§5.7) |
| Q3 | Where does the core live? | Proposed: `crates/core` |
| Q4 | First wrappers | Proposed: Swift and Python, after 1.0.0 |
| Q5 | Expose path, origin and reject to TypeScript servers? | Proposed: yes, in 1.0.0, as a separate PR after 4.4 |

## 12. Not verified

- Linking for iOS. `cargo check -p native --target aarch64-apple-ios` passes.
- Anything on Android.
- Third-party UniFFI generators: neither their quality nor which UniFFI versions they support.
- The split of TypeScript rules in §6.2 comes from a code audit. Each row is re-read in its phase
  before code moves.
