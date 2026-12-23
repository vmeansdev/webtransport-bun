# Test harness and fixture contracts

These rules supplement the [test contract index](TEST_CONTRACTS.md).
They describe repository checks, internal boundaries and controlled
workloads. Public API behavior follows [SPEC.md](SPEC.md).

## Wait scanner

- Scan package tests, both interop test trees, the interop addon server,
  browser helpers, the IWA runner and its example app. Include the
  configured JavaScript and ES module files alongside TypeScript.
- Within tests and tools, permit raw waits inside `nextWithTimeout` and
  `readWithTimeout` only at their canonical definitions in
  `packages/webtransport/test/helpers/harness.ts` and
  `tools/interop/browser-helpers.ts`. A same-named helper elsewhere cannot
  exempt a test wait. Violations identify the file, line and helper rule.
- Permit synchronous `next(deadlineMs)` polling. Supplying an argument does
  not exempt a call used with await, an async return, a Promise combinator,
  promise chaining or an assertion using resolves or rejects.
- A non-test example may define its own bounded helpers. That exception
  covers only waits inside the helpers. For an application loop intended
  to live with the session, place `// bounded-wait: open-ended - <reason>`
  on the same line or immediately above the statement. A hyphen or em dash
  and at least three words of explanation are required. Each annotation
  covers one wait. Report the annotated count by file. Reject malformed
  annotations, and never let an annotation exempt a test or tool.
- A clean scan exits successfully without stderr. Report each uncovered
  wait separately and exit with failure if any remain.

## Structure check

- Production TypeScript in `packages/webtransport/src` and `scripts`, and
  Rust in the native, WASM, reference and adversary crate source trees,
  have a 300-line ceiling. Count a final unterminated line once. A final
  newline terminates a line without adding another. Apply the same rule to
  legacy modules. On failure report the path, actual size and maximum.
- Exclude `.test.ts`, `_tests.rs` and files under a `tests` path segment.
  A Rust directory ending in `_tests` is test-only if it has a sibling
  coordinator with that directory's name plus `.rs`. Other similar names
  receive no exemption.
- Reject runtime cycles in the package source. Name the cycle and the
  participating files. Statement-level type imports and re-exports erase
  the module request. Inline type specifiers still leave a runtime request
  under verbatim module syntax. Include value, namespace, side-effect and
  wildcard dependencies. Dynamic imports are outside this static graph.
- Keep the WASM crate sans-IO. Reject direct N-API, Tokio or wtransport
  dependencies in its Rust source, with a WASM-specific diagnostic.
  Structure violations exit with status one. Clean inputs exit with zero.

## Native environment and resources

- Detect libc only on Linux. Prefer a reported glibc runtime over filesystem
  hints. If no usable result is available, try the GNU candidate on Linux
  x64 unless musl is detected. A report failure must not escape detection.
  Unsupported-target diagnostics name the OS, architecture, known libc if
  any, and refusal reason. Other platforms omit the libc suffix.
- Trust the workspace addon directory only outside `node_modules` with
  `crates/native/Cargo.toml` present in the expected repository layout.
- Scope live QUIC session counts to the selected server. Removing a session
  removes its contribution. Datagram reader lifecycle and capacity have
  separate signals. A capacity wake neither closes the reader nor wakes a
  listener waiting only for session termination.
- Retain the identity of an Error used as a stream failure cause. For a raw
  string containing a reset code, expose a structured code as the cause.
  A server closing with pending callbacks arms the configured deadline and
  cancels that same timer when the callbacks finish first.
- With no read-group factory or grouping disabled, direct reading does not
  count as fallback. With grouping enabled and a factory configured, a
  handle missing the feeder method incurs one fallback. A missing active
  stream ends the direct reader with EOF in each case.

## Reference placement

- Use the first eight destination-ID octets for 32-bit FNV-1a. Start at
  `0x811c9dc5`. For each byte, XOR before multiplying by `0x01000193`
  modulo 2³². Ignore suffix bytes. Reduce the result modulo the number
  of shards. An incomplete prefix or zero shards yields no placement.
  Slot indices start at zero and the corresponding server IDs start at one.
- Validate 1–64 shards, target slots below the count, and opening ID lengths
  8–20 bytes inclusive. The registered opening length is 20. The 11-byte
  server-ID form is allowed as a control and bypasses opening hash placement.
  Shorter-than-eight-byte IDs cannot be hash placed.
- For targeted generation select the first draw reaching the requested
  slot and report all draws including rejects. Untargeted generation takes
  one draw. The fixed seed-seven smoke fixture checks 40,000 draws across
  four slots. Allow 9,400–10,600 each, a broad tolerance of roughly seven
  binomial standard deviations around 10,000. This detects material bias
  in this fixture and does not establish uniformity for arbitrary seeds.
- Record the first opening ID and its clock sample only in the calling
  connect task. Taking the record consumes it. Outside the task, generation
  still returns an ID without repopulating the record.
- Partition a cohort by global index modulo process count. Shares must
  sum to the cohort for valid worker counts. A zero worker count or an
  index outside the worker range gets no assignments.

## WASM defaults and lifecycle

- Export frozen WASM limits and rate limits. Each numeric default has type
  `number` even though its property is read-only. In strict mode a write
  throws `TypeError`. Subsequent normalization still defaults to 2,000
  sessions and 20 handshakes per second.
- The in-memory ticket store returns the stored bytes on first take and
  consumes the entry. A subsequent take without a new put returns null.
- Handshake confirmation is false during the live handshake and true
  after it completes on either endpoint. Unknown handles have no pending
  handshake and report confirmed, but cannot report accepted early data.
- After STOP_SENDING cleanup retire the affected send half and the peer's
  matching receive state. A further low-level write must see a closed
  stream. A transient block or a still-pending stop is insufficient.
- Track only peer-opened streams for receive credit. Releasing a refused
  peer stream returns its credit. Keep a due grant pending while CONNECT
  output is backlogged. Once writable, the newest limit must be visible.

## Certificate rotation

- For positive finite validity, floor to whole days and clamp to 1–14.
  Use the effective lifetime for both initial and replacement generation.
  Rotate before expiry by the smaller of two days and a quarter lifetime.
  Measure expiry from the same integer Unix start second supplied to the
  generator (the current whole second minus 3,600 seconds). Convert it
  to milliseconds before adding the lifetime. Charge generation and
  distribution time against that deadline. Deliver the newly generated
  certificate to the callback and expose it as `currentCert`. A failed
  generation leaves the previous certificate intact.
- Maintain one pending timer with a delay of 1,000 through 2³¹ − 1 ms.
  Stop cancels it. Repeated stop is harmless and stopping within the
  rotation callback must prevent rescheduling.
- A generation exception becomes `E_INTERNAL` with its original cause.
  A distribution exception retains its own detail. Report either once
  through the error hook or via the console when that hook is absent.
  Retry after 60 seconds unless stopped. Successful retry does not repeat
  the previous error.

## HTTP and QPACK controls

- Accept the legacy WebTransport enable identifier `0x2b603742`. For the
  two maximum-session identifiers, use the larger advertised value, taking
  absent values as zero. Equal announcements never double the limit.
- Apply the decoded section limits of 64 KiB and 256 fields as each
  reference expands. Stop before appending the first field beyond either
  limit. Multiple references to the same entry require only its original
  insertion. The internal absolute insertion ordinal starts at one, so
  zero cannot identify an entry.
- Stage a field section's dynamic insertions until the entire attempt can
  succeed. A fallback must discard every staged insert, preserve table
  capacity and leave the original insertion count unchanged.
- The raw client accepts a comma-separated list of SHA-256 pins, ignoring
  surrounding whitespace and empty fields. Preserve all valid nonempty
  digests in input order.

## Room fixture

At 30 frames per second with 1,150-byte datagrams, round the requested
bits per frame up to whole packets, with at least one per frame. Count
expected deliveries as the sum over rooms of packets sent in that room
times the number of other members. Report received divided by expected,
rounded to four decimal places, or zero with no expected recipients.
A malformed join returns `{"error":"bad join"}`, increments the failure
count once and closes that session with code 4000.

## Latency measurements

- Follow the [shared wire layout and histogram format](TEST_CONTRACTS.md#reference-latency-measurements-and-soak-tools).
  The histogram uses nearest rank, rounding the requested fraction times
  bucketed count up with a minimum rank of one. Report the midpoint of
  a logarithmic bucket and retain the actual raw maximum. At 15 ms the
  combined quantization bound for two readings must stay below 0.1 ms,
  half the comparison band.
- Restore summary statistics on round trip. Reject incompatible resolution
  or a bucket index outside the histogram. Compute skew as recorded total
  minus bucketed count. Use only bucketed samples for percentiles.
- Read and write only the supplied view. A truncated encode must state
  the required size. Echo updates require a valid version-two
  header with room for the field, and preserve the other fields.
  A version-three reflection requires valid magic and 48 bytes. Reject
  insufficient or unmarked buffers without modification. Clear intended
  time, place server send time in actual, carry the client's original send
  time in echo and update sequence, hold duration and class.
- Use the direct monotonic clock when fast calibration is disabled or fails.
  Two samples of the offset 200 ms apart must differ by less than 1,000 ns
  and the larger spread must be below 50,000 ns for the Bun fast path.
  Direct reads have zero calibration residual. For the 50 ms sleep control,
  require over 40 ms elapsed and compare against a second monotonic clock
  within 100 ms to accommodate scheduler delays.

### Repository workflow tests

- Required steps must be present, unconditional and blocking. The workflow
  tests parse YAML and inspect the specified shell commands. Hosted checks
  establish whether those commands run. Local CI runs with strict shell
  flags. Read Rust and cargo-audit versions from the release policy, export
  the toolchain, format, audit both lockfiles, run the vendored suites and
  build native before running package tests. Run WASM Rust, Bun and browser
  interop locally. Invoke the repository NAPI CLI with the pinned Rust.
- The installed Safari, Firefox and Chrome checks run independently on
  macOS, with a matrix browser variable. Download the WASM job package
  before these checks and the separate macOS WebKit run. Use fresh Firefox
  and Chrome profiles, open Safari with the OS launcher, and race result
  delivery against a finite timeout. Playwright defaults to Chromium and
  selects WebKit or Firefox explicitly after installing the requested engine.
- Disable direct root npm publication with a failing command. Select next
  for prereleases and latest for stable versions, after validating the tag.
  Reject an absent stage ID. Expose that ID as the job output and include
  the approval command in the step summary. The supply-chain workflow
  accepts only manual dispatch on a version tag, defaults to no permissions
  and uses a read-only job without secrets or OIDC. Verify the exact version
  is live, record installation with scripts disabled and record the
  signature audit before uploading the records.
- Schedule release record verification at 05:17 UTC daily. Stable gates
  require the pending tag and ready verification. Candidate attachment
  fetches this run's artifacts, redacts host paths, hands the same fragment
  to upload and cannot create a new prerelease. Fail if a release identity
  does not record the stamped package version.

### Cleanup and late delivery

- A server pin lookup without a default hash fails with E_TLS. When both
  startup hash sources are empty, reject startup and close the endpoint
  and transport exactly once. If receive registration fails before adoption,
  attempt endpoint cleanup first, then release UDP even when that attempt
  throws. Preserve the registration error. Completed server shutdown retains
  the final TLS snapshot and default pin.
- An already-dispatched datagram callback arriving after cancellation
  releases its retained reservation once, records one drop and returns
  without enqueueing. Closed endpoint connection statistics are null and
  must not call the engine. A cleared weak stream owner is removed by
  idle sampling even before finalization.
- Windows file tickets use a path-based read and an exclusive string flag
  without POSIX mode on temporary creation. The cross-platform subprocess
  probe checks dispatch shape. Windows CI verifies filesystem behavior.

### Compiled socket dispatch

On a privileged Linux loopback host, exercise the compiled reuseport filter
with 4 and 24 sockets. Check the actual receiving socket and steering
counter for each independent placement vector. Include 7, 8, 11 and 20 byte
IDs, varied suffixes and repeated packets. Record the kernel and object
identity. A successful build alone cannot establish dispatch behavior.

Generate little-endian IDs with SplitMix64. Check every ID against the
independent zero-based routing rule for 1, 3, 4, 24 and 64 shards. The
four-shard reference counts also pin the input corpora.

| Seed | ID bytes | Draws | Counts in socket order |
| --- | ---: | ---: | --- |
| 7 | 20 | 40,000 | 10036, 9985, 9959, 10020 |
| 0 | 8 | 4,096 | 1012, 1022, 1017, 1045 |
| u64::MAX | 13 | 4,096 | 1031, 1009, 988, 1068 |
| 916 | 20 | 4,096 | 991, 1056, 1032, 1017 |

For each compiled filter, send five fixed opening prefixes five ways each,
64 individual bit flips and 512 seeded opening IDs. Probe a seven-byte ID
plus first, last and unmapped eleven-byte server IDs. Require 605 packets
total and just two fallbacks, for the short and unmapped IDs.
