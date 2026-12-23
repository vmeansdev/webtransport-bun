# ARCHITECTURE.md

## Overview
The native engine is a Rust library without a host language, and thin adapters put it into one:

| Crate | What it is |
|---|---|
| `crates/core` (`webtransport-core`) | Servers, clients, sessions, streams, budgets, limits and shutdown. It reads no environment variable, writes to no stream, never aborts and knows neither JavaScript nor C |
| `crates/native` | The Node-API addon of the npm package. It parses options, settles Promises and hands events to JavaScript |
| `crates/ffi` (`webtransport-ffi`) | The C library, `libwebtransport`. See [C_API.md](C_API.md) |
| `crates/uniffi` (`webtransport-uniffi`) | The core for languages that UniFFI generates code for. `bindings/swift` and `bindings/python` are packages over it |

An `Engine` owns the runtimes, sessions, pools and tables of one library user. The addon has one per
process. A C program makes its own, and two do not see each other. `scripts/check-structure.ts` keeps
Node-API out of the core. [RFC_GENERIC_CORE.md](RFC_GENERIC_CORE.md) has the reasons.

QUIC/HTTP3/WebTransport is implemented by wtransport. JS/TS code provides:
- ergonomic API
- Node stream wrappers
- error normalization
- tests

## Native resumption storage

Each client TLS identity remembers key exchange hints for up to 256 server
names. At capacity, existing hints can change and new names are ignored.
The ticket map separately retains up to 256 server names with at most eight
tickets each. Importing a vault skips new names when the map is full.
A newly issued ticket for a new name can evict an existing server. Both
paths discard the oldest ticket on overflow. Taking a ticket removes the
newest one. Each connect reads the shared store through its own view, which
records whether that connect took a ticket allowing early data.

The WASM client also retains at most eight TLS 1.3 tickets per server name
and takes the newest first. The WASM store has its own server-name capacity.
With 0-RTT disabled the endpoint allocates no resumption store. Enabled
endpoints own separate stores unless process sharing is explicitly enabled.
A pinned WASM client reuses one TLS config per pin set, so a ticket hydrated
into a fresh endpoint still matches it. That cache keeps the 64 most recently
used pin sets; a ticket for an evicted set resumes with a full handshake.
On connection, an enabled endpoint schedules 64 extra drive opportunities
during transmit polls to flush session tickets and retires the entry on the
last poll or when the connection disappears.

## WASM host reservations and close

The JavaScript host mirrors retained bytes globally, per connection and session
pair, and per stream for stream payloads. Refused tokens return immediately.
Release subtracts only the retained balance of its owner, removes empty keys
and returns each token once. A successful engine release can drive progress.
Each progress pass wakes one writer, prioritizing the oldest outstanding need.
Closing connections precedes returning held reservations. The endpoint flushes
close frames before freeing the engine and wakes all remaining writers.

## UDP send-ring diagnostics

With diagnostics armed, only a successful transition to full begins an episode.
Repeated marks and marks for a stale generation count as rejected attempts.
Draining completes one open episode. Repolling replaces a registration without
incrementing the waiter count. Removal decrements the count exactly once.
A disconnected flusher reports a broken pipe and clears a restored priority
mark without waiting for capacity.

## Threading model
- An `Engine` owns two dedicated Tokio runtimes, each started on first use
  with an exact constructor contract. The addon keeps one engine per process:
  - **Server runtime** (`wt-server`), `Builder::new_multi_thread().worker_threads(2)`:
    drives server accept loop, server-side sessions, and stream bridges. The
    count is resolved by `server_worker_threads()` rather than written as a
    literal: it is 2 unless `WEBTRANSPORT_NATIVE_SERVER_WORKERS` names another
    integer in 1..=8; any other value logs one warning and falls back to 2.
    That override is an unsupported internal knob for measurement-campaign A/B
    runs only — 2 stays the shipped default, because every alternative
    measured worse (macOS: 89k/s at two, 82k/s at four, 48k/s at ten). The
    effective value is readable through the internal
    `__TESTING__.serverInternals(server).serverWorkerThreads()`.
  - **Client runtime** (`wt-client`), `Builder::new_multi_thread().worker_threads(1)`:
    drives client connections and client-side stream bridges.
- `new_multi_thread` is required for both. Synchronous N-API entry points call
  `Runtime::spawn` without a permanently driven `block_on`; replacing these
  runtimes with `Builder::new_current_thread()` would leave spawned work without
  a continuously driven executor. The two builders provide separate,
  independently driven server and client executors.
- The server runs **two** workers, not for parallelism in the abstract but as
  independent headroom on top of the delivery-path fix described below. Two is
  not proven optimal, and higher is not better: on macOS, two workers delivered
  89,002/s, four delivered 81,682/s, and ten delivered 48,042/s. Nothing here
  justifies `available_parallelism()`. The only Linux host available has 4 vCPU
  and only the one- and two-worker arms were testable on it, so the count is not
  calibrated to production hardware. The default is a constant, and the only
  override is the unsupported `WEBTRANSPORT_NATIVE_SERVER_WORKERS` campaign
  knob described above: every measured alternative was worse, so there is no
  supported way to change it.
- The client runtime stays at one worker. Every delivery measurement covers the
  server receive path only; raising the client for symmetry would be an
  unmeasured change.

### Other native threads

Besides the two runtimes, the addon can run these threads. Only the first is
always present; the others exist only when their feature is in use:

- **napi-rs's async runtime**, which drives every `Env::spawn_future` and
  `SpawnSettled::spawn_settled` call:
  the per-datagram read, batch read, send and discard paths below, and the
  stream read group's `next()`. Server TLS rotation (`updateCert`,
  `updateTls`, `replaceSniCerts`, `upsertSniCert`) also parses its PEM here,
  under the server state lock, bounded by `MAX_SNI_ENTRIES` entries per call.
- **`wt-egress-pacer`**: one OS thread per process, started on first use of
  the experimental egress pacer (`ServerOptions.egressPacer` or
  `WEBTRANSPORT_PACER_PPS`). It owns the paced-mirror schedule.
  The worker retires after five seconds of continuous idle time measured
  with a monotonic clock. Notifications preserve that deadline. Queued work
  takes priority at expiry and starts a fresh idle period after processing.
- **`wt-quic-recv-<serverId>`**: one current-thread runtime on its own OS
  thread per server, only with the unsupported
  `WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME=dedicated` knob. It runs quinn's
  endpoint driver (UDP receive) off the `wt-server` workers.
- **`wt-udp-send-batch`**: the cross-connection `sendmmsg` flusher, only with
  the unsupported `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH` knob.
- **`wt-reflect-sender`**: one OS thread per process that sends the internal
  datagram reflector's replies, started on the reflector's first use. The
  reflector is reachable only through `__TESTING__.serverInternals`.
  Its queue drains in submission order. Optional ring bypass hints are
  single-use and keyed by peer address. A repeat mark refreshes the hint.
  At 50,000 peers, admission first removes hints older than one second.
  A hint exactly one second old remains valid. If no slot opens, admission
  refuses the new peer. Cancellation removes the address's shared hint.
  Overlapping copies read the original bytes. A failed sender startup
  publishes no rule and permits retry. A full or disconnected queue retains
  no rejected charge. Peak occupancy includes pending reservations. Queue
  residence is attributed to the admission phase, with crossings and
  rejections recorded separately. Dequeue releases occupancy before the
  job runs. A panic in a job must leave the drain available for later work.

### Datagram delivery must not hop between runtimes
- `readDatagram`, `readDatagramBatch`, `sendDatagram`, and per-datagram
  `discardDatagram` run **directly on the N-API runtime** that
  `Env::spawn_future` provides (`spawn_settled` spawns there). They must not be wrapped in `server_runtime().spawn`,
  and `scripts/check-doc-truth.ts` pins that. Client single and batch reads and sends stay on the N-API executor without `client_runtime().spawn`. Reads await shared receive state directly. Sends reserve their place synchronously before awaiting backpressure. Waiting for connection drain remains a separate lifecycle operation.
- Dispatching it as `env.spawn_future(async { server_runtime().spawn(...).await })` was a
  **root-cause availability defect**, not a performance nicety. `server_runtime().spawn`
  called from the N-API runtime is a spawn from *outside* the server runtime, so
  every delivery landed in that runtime's **injection queue**. A worker reaches
  the injection queue either by running dry — which drains it in bulk — or on a
  tick that takes **exactly one** task, and tokio time-targets that tick at one
  check per 200µs of work. Under sustained load the worker's local queue never
  ran dry, so every delivery trickled through the tick path at ~5,000/s. The
  server ingested datagrams off the wire normally and then discarded 80-95% of
  them, a cliff rather than a ceiling: delivered throughput fell about 10x in
  response to a 2x rise in offered load, with the same floor on macOS and Linux
  despite a 32x difference in receive-path cost — a scheduler policy constant,
  which is exactly why a cheaper receive path never moved it.
- Confirmed by falsifier, not inspection: pinning `global_queue_interval`
  disables tokio's tuner, and `delivered x interval` held constant at
  ~93,000 ± 3% across a 64x span of the knob (2 → 47,930/s, 127 → 726/s).
- Removing the hop is what fixes it: at one worker, 5,266 delivered/s with 95%
  dropped became 84,823/s with none dropped, a 16.1x improvement; at two workers
  it is slightly faster on about 10% less CPU. Two workers alone would only have
  made workers run dry often enough to dodge the tick path, which a busier
  server or a larger session count could undo.
- The hop is safe to delete on those four paths: `read_datagram_for_session`
  and `read_datagram_batch_for_session` only lock a Tokio mutex and receive
  from a Tokio mpsc; `send_datagram` awaits a Notify plus a timer deadline then
  makes a synchronous quinn call; per-datagram `discard_datagram` is the read
  path plus an optional `tokio::time::timeout`. napi-rs's current_thread
  runtime already has a time driver. Measured at one worker: send
  5,213 → 55,306/s (echo 15% → 100%); discard 5,374 → 83,479/s (94.5% → 0%
  dropped). Stream open/accept and the bulk `discard_datagrams` loop **keep**
  their hops: opens never bound the cadence (~1,530/s either way), and the bulk
  drain is one spawn then a native loop that must not monopolise the JS thread.
- For native stream discard, the accept loop records direct completions in
  the session's cumulative counter without waking the wrapper on every
  stream. Direct consumers observe the count at their bounded deadline.
  A wrapper that drains an already queued handle records completion and
  wakes its waiter immediately.
- `scripts/check-doc-truth.ts` source-policies both runtime declarations, their
  individual worker counts, and their dedicated thread names. It rejects a
  worker count derived from `available_parallelism()`, and pins the server
  resolver's default of 2, its `1..=8` bound on the environment override and
  its warn-and-fall-back handling of a bad value, so the documented
  constructors and the implementation cannot drift silently.
- Isolation prevents same-process deadlock when client and server share a process (e.g. tests).
- All wtransport objects are owned and driven on these runtimes.
- JS calls enqueue commands to the runtimes via bounded channels. Datagram
  read, batch read, send, and per-datagram discard are the exception: they run
  directly on the N-API runtime rather than hopping onto the server runtime first.
- Data reaches JS by pull, not push (see "Event delivery batching" below).
  ThreadsafeFunctions (TSFN) carry control events only, batched where they can
  arrive in bursts: server session events, client connect results and close
  notifications, and `log` hook events. Datagram and stream payloads never
  travel through a TSFN.

## Object model and lifetimes
- ServerHandle: owns UDP socket and accept loop.
- SessionHandle: created by server accept loop or client connect; owns:
  - datagram send queue
  - datagram recv queue
  - stream accept queues (uni/bidi)
  - stream registry (for shutdown)
- StreamHandle: per QUIC stream; owns:
  - bounded outgoing byte queue
  - bounded incoming byte queue
  - cancellation signals (reset/stopSending)

All handles are ref-counted; runtime keeps the authoritative registry. JS side holds opaque ids.

## Bounded queues and budgets
All buffering must be bounded and accounted for.
- Global budget: maxQueuedBytesGlobal
- Per-session budget: maxQueuedBytesPerSession
- Per-stream budget: maxQueuedBytesPerStream

Rule: before enqueueing a buffer, atomically reserve bytes from budgets. If reservation fails:
- for streams: apply backpressure; if writer exceeds timeout, reset stream / error
- for datagrams: apply backpressure; if exceeds timeout, reject Promise

Release reservation as bytes are handed off to wtransport (outgoing: the write bridge writes with the transport's partial `write` and gives bytes back in steps of at least 16 KiB as they are accepted, the rest when the piece is done or dropped) or handed to JS consumer (incoming). Incoming, a stream keeps the reservation of its most recent read until its next read begins, a STOP_SENDING or its release, because the JS readable reads one chunk ahead of its reader and that chunk may still wait in the readable's queue (`ReadHold`; `docs/SPEC.md`, "Read-ahead").

### Native stream send admission
Stream writes reserve send bytes stream first, then session, then global
(`crates/core/src/client_stream/send_budget.rs`), so a narrower refusal
never touches the global counter. While nobody in the session waits and
nobody waits in its server's line (below), a write reserves its piece
directly. A write that cannot joins the session's
admission line (`client_stream/send_admission.rs`, held in the session's
metrics on both client and server): places in join order, at most one per
stream, because each stream's write gate lets one write at a time through.
A step is the minimum of 16 KiB, the remaining bytes and the largest
reservation allowed by the stream cap and the session and global send
halves. Only the first place whose own stream has room for one step may
reserve. It asks for one step while another ready
place exists, else for all the room there is. Every join, every leave (for
any reason: admitted, timed out, dropped, stream or session ended) and
every send release wakes that first ready place, and a woken place that is
not first passes the wake on, so session-tier refusals never poll. Release
subtracts the counters before reading the line's length and a waiting write
joins before it attempts, all SeqCst, so one side always sees the other.

Global bytes are ordered across the sessions of a server by the server's
send line (`client_stream/send_admission_server.rs`, held in the server's
metrics; a client session has its own metrics, so this matters on a
server). It holds one entry per session, in the order sessions first waited
on the global tier, and a session holds its entry only while it can use
global bytes: it has a ready place and its own send half has room for that
place's step. While the server line holds anyone, a session's first ready
place may take global bytes only if its session is the front; otherwise the
session joins the back (once) and wakes the front. An admitted session leaves
the server line and rejoins at the back for its next piece, so sessions take
turns, one step each while another session waits. A global refusal joins the
server line and, if that made it the front, attempts once more; a release
subtracts the counters before reading the server line's length (SeqCst), so
a release between the refusal and the join is not lost. Whoever removes an
entry, for any reason (admitted, refused by its own session or stream, its
last place gone, the session ended, its metrics dropped), then wakes the
front with no session lock held: wake-front reads the front, locks that
session's line, wakes its first ready place if the session can use bytes, and
otherwise removes the entry and tries the next. A session joining behind a
front wakes it the same way, and a write admitted on the fast path while
the server line is non-empty does too, since its bytes may have left the
front unable to take a step. So a session whose half is full (a peer that
reads nothing) never holds the front, and nothing on the send path polls.
Memory: one entry per session with a waiting write.

The write gate (`client_stream/write_gate.rs`, in the half's shared
`WriteState`) is a fair async mutex held from a write's first piece to its
last; writers waiting for it hold only their own source buffer. The FIN is
decided under a small mutex over one `FinState` (`Idle`, `Writing`,
`WritingFinWanted`, `FinWanted`, `FinQueued`): a FIN is queued only while no
write is active, no write starts once it is wanted, and a write that leaves a
prefix resets the half before it gives the gate up. Lock order: the write
gate (async, may be held across awaits) before the line's mutex or the FIN
mutex; the line's mutex and the FIN mutex are each held for a few stores
only, never together and never across an await, and no reservation is
released or dropped while the line's mutex is held (a release takes it). A
session's line comes before the server line, which is held for one push,
remove or read; no session's line is locked while another session's line is
held, and wake-front holds at most one.

Below the line, the vendored quinn-proto shares the peer's connection
flow-control credit among waiting streams. Streams that received zero
bytes in their last round go first, FIFO within each group. Each gets
a share of at least 1,200 bytes when dividing available credit. The
connection window still caps total bytes sent (`vendor/quinn-proto-fork/VENDORED.md`). A share lasts one round, and
a spent share holds a stream back only while unacknowledged data guarantees
the acknowledgement that runs quinn's driver again: quinn does not wake its
driver for a blocked write, so a stream queued with nothing in flight would
otherwise sleep with the peer's window open. Without it the first woken
stream took every increase, and admitted bytes of 64 streams waited up to
10.7 s.

## Delivery to C

The C library calls nothing back. A caller submits an operation to a completion queue and takes its
result from there:

- Submitting reserves the operation's slot, or fails with `WT_E_QUEUE_FULL`. So the queue's capacity
  bounds what is pending, and an accepted operation always has room to complete.
- Each accepted operation completes exactly once. Cancelling, closing the queue and shutting the engine
  down race with the result for that one completion. A `shuttle` model checks the races.
- A received buffer is lent without a copy and keeps its receive-budget reservation until released.
- Handles are numbers with a generation. A stale one is refused.
- Every exported function catches panics, so none crosses into C.

## Event delivery batching (mandatory)
Do not call into JS per packet/frame. The native side never calls into JS to
deliver data: it fills bounded queues, and JS pulls from them, so a slow
consumer is backpressure by construction.

- **Datagrams:** the session's `incomingDatagrams()` iterator calls the
  addon's `readDatagramBatch(max)`, which resolves with up to
  `WEBTRANSPORT_DATAGRAM_BATCH` (default 64, at most 256) queued datagrams per
  Node-API crossing; `WEBTRANSPORT_DATAGRAM_BATCH=0` falls back to one
  `readDatagram()` per datagram. See `docs/SPEC.md`, "Incoming datagram
  delivery".
- **Server stream reads:** one process-level read group serves every
  server-accepted stream. JS grants each stream read credit, and one
  `next(maxEntries)` crossing returns the queued chunks of every stream that
  has credit. A crossing takes at most 4096 entries. Its byte target is
  1 MiB, but the first entry can exceed it to ensure progress. Terminal
  entries cost no bytes. The feeder counts each data read in `data_entries`
  and its batched subset in `batched_entries`. Client streams, and every
  stream with `WEBTRANSPORT_STREAM_READ_GROUP=0`, pull per stream instead. See
  `docs/SPEC.md`, "Incoming stream chunk delivery".
- Nothing is read from QUIC for a queue that is full: the byte budgets below
  are reserved at ingest, so an unread queue leaves the rest in the transport
  under QUIC flow control.

## Node stream integration
Streams are exposed as Node streams implemented in JS:
- JS creates a Duplex/Readable/Writable wrapper around an opaque native handle id
- `_write` calls the handle's Node-API `write(chunk)`, which reserves budget and
  enqueues; it waits (backpressure) while the budget is full
- `_read` pulls the next chunk (through the read group or the handle's own
  read) and `push()`es it, so `highWaterMark` decides how far ahead JS reads
- A slow JS consumer stops pulling; native stops reading from QUIC once that
  stream's budget is reserved

## Shutdown ordering (must be deterministic)
1. Server close:
   - stop accept loop
   - close all sessions
   - close UDP socket: once the server is idle, `close()` waits for every
     holder of the socket (the endpoint driver and, with send batching, the
     flusher thread) to let go, for at most 1 s and never past the current
     drain phase, so on most paths the port can be bound again as soon as
     `close()` resolves. A wait that runs out is logged at debug level; it
     is not an error. After the abort phase `close()` does not wait for the
     socket.
   - end the endpoint driver: quinn keeps it, and the socket, until every
     connection's closing period (three probe timeouts) is over, because only
     a live driver can repeat the close to a peer that missed it. `EndpointCut`
     bounds that: it drops the driver 5 s (`ENDPOINT_LINGER`) after the server
     went idle, or after the abort phase aborted what was left, and quinn then
     ends every connection driver. The linger is separate from the wait above
     and longer than the closing period of a connection with no measured round
     trip (about 3 s), so a client still in its handshake hears the close
     again. A retained connection clone keeps the socket regardless. The
     linger holds little memory for sessions that ended properly: once both
     sides have closed, the vendored quinn-proto drops an established
     connection after at most 1 s (`MAX_DRAINING`), on running servers too.
     Peers that vanished without a close keep their state for up to the 5 s.
   - stream bridges (the tasks moving a server stream's bytes between QUIC
     and its handle) are not counted as work `close()` waits for; a close
     that reaches its abort phase aborts them after the session sweep, and
     each aborted bridge resets or stops its stream
   - a server whose JavaScript environment (a worker, say) is torn down
     without `close()` is closed by that environment's cleanup hook through
     the same steps, because a runtime need not finalize the server's handle
     at teardown (Deno 2.9.3 does not, and the server kept accepting). Each
     server is noted under its environment at create and forgotten once its
     `close()` has drained or its handle is finalized; `close()` marks it
     closing on the JS thread before it returns, so the hook never closes a
     server twice, and one hook per environment serves all its servers. The
     hook runs on the environment's JS thread, so it only starts the close:
     it takes the event callbacks of every server still noted back and
     aborts them there, a closing server's included, so no runtime thread
     releases them while the host tears them down, and stopping the accept
     loop, closing every session and ending session events never wait. The drain
     runs on the server runtime's handle taken at create, within `close()`'s
     own grace, abort and socket bounds; a drain that times out is reported
     on stderr. `close()` takes the same first step on the JS thread before
     it returns, and its drain owns the server, so a handle finalized while
     a close is in flight (Bun finalizes it at a worker's teardown) leaves
     the drain intact. Its promise settles through a callback the host
     finalizes at teardown, so a close still draining when its worker is
     terminated settles nothing: napi-rs's own `async fn` promises settle
     through a callback with no finalizer, and Node aborted the process when
     one settled after the worker was gone. It rejects with an `Error` whose
     `code` is its `E_*` code (`napi_error::Failure`), and rejects rather
     than throws when its first step fails. The server session methods and
     the client session's datagram and drain methods settle the same way
     (`promise_napi::SpawnSettled`, run on the N-API runtime where
     `Env::spawn_future` ran them): their futures own what they read, never
     the handle, a value is made into JS on the JS thread, and a task that
     ends unsettled rejects with `E_INTERNAL`. The client session's stream
     opens and accepts and its connection-closed wait, the TLS rotations and
     the read group's `next()` settle the same way, with futures that own the
     queue, the server core or the group rather than the handle (they were
     `async fn(&self)`, which read a handle finalized at the worker's
     teardown). The stream handles' reads, writes, read-group feeds, finish
     and sink waits settle the same way: each handle keeps its state in an
     `Arc` core, and every call's future owns a clone of it, so a handle
     finalized with a call in flight (the finalizer still marks the stream
     abandoned) leaves the call's state intact. No `#[napi] async fn`,
     `Env::spawn_future`, `execute_tokio_future`, `Env::create_deferred`
     (`JsDeferred`) or `AsyncTask` remains in the addon, and
     `scripts/check-rust-lints.ts` refuses one, `#[napi]` applied through
     `cfg_attr` included. A stream write copies its chunk on the JS thread as the
     arguments are read: a napi-rs `Buffer` argument dropped by the write's
     future on a runtime thread is released through the environment that
     loaded the addon first, which crashed a worker that wrote. The client's environment
     hook (`client/env_teardown.rs`) shares the bookkeeping in
     `env_teardown.rs`, and closes every session the environment still
     holds, taken or not, with code 0, after taking back its callbacks.
2. Session close:
   - stop read/write tasks
   - resolve/reject pending datagram send Promises
   - terminate iterators
   - destroy Node streams (emit errors/end)
3. Runtime shutdown:
   - ensure all tasks join
   - drop registries

No pending Promise may remain unresolved after close.

## Rate limiting and limits enforcement
Server handshake, in order:
1. A new connection attempt (its first Initial packet) reaches the accept
   loop. Before any cryptographic work it must take a `maxHandshakesInFlight`
   slot, or it is refused with QUIC `CONNECTION_REFUSED` (client:
   `E_LIMIT_EXCEEDED`). The `handshakeTimeoutMs` budget starts here.
2. The QUIC and TLS handshake runs and the CONNECT request is read.
3. The per-IP handshake token bucket and the per-IP / per-prefix session caps
   are charged against the now-validated peer address; a refused peer gets
   HTTP 429 (`E_RATE_LIMITED`). They are deliberately not charged in step 1:
   without a QUIC Retry the Initial's source address is spoofable.
4. `maxSessions` is checked; over it, the session is accepted and closed with
   code 3992 (`E_LIMIT_EXCEEDED`).
5. The CONNECT request is accepted; the slot from step 1 is released and the
   handshake latency histogram records the time since step 1.

Steps 2–5 share the one `handshakeTimeoutMs` budget. Running out at any point
drops the connection, releases the slot and counts in `limitExceededCount`
(except while a 429 or `maxSessions` rejection is being sent, which is already
counted). So what bounds the work done before the peer is validated is
`maxHandshakesInFlight` × `handshakeTimeoutMs`, not the per-IP buckets.

Streams and datagrams, before they are queued:
- apply per-IP token buckets for stream open / datagrams ingress
- apply the global cap (maxStreamsGlobal) and per-session caps (max streams per session)
If enforcement fails:
- refuse with E_RATE_LIMITED or E_LIMIT_EXCEEDED (stable codes)

## Observability
- all drops, limit rejections, backpressure timeouts must increment counters
- metricsSnapshot reads a stable atomic snapshot (no blocking)
