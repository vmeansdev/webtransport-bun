# Compatibility and support policy

The matrices below are the configured 1.0 release targets. They are not current
support claims while `docs/release-status.json` has no passing `support.tested`
tuples. A target becomes supported only when that manifest records its
commit-bound passing evidence.

## Runtime targets

- **Bun**: only stable 1.5.x releases are targeted. CI exercises 1.5.0 in the full Linux suite and the three-OS matrix. Candidate evidence is pending.
- **Node**: `>= 18` (`engines.node` in the package). The CI package-consumer
  job runs on Node 18.20.4, 20.19.0 and 22.23.1 (evidence pending)
- **Deno**: npm + Node-API addon support target. The same job runs on Deno
  2.9.3 (evidence pending)

## Platform matrix (shipped prebuilds)

| OS      | Arch  | Target         | Status    |
|---------|-------|----------------|-----------|
| macOS   | arm64 | darwin-arm64   | candidate; evidence pending |
| macOS   | x64   | darwin-x64     | candidate; evidence pending |
| Linux   | x64   | linux-x64-gnu  | candidate; evidence pending (glibc >= 2.28; see below) |
| Windows | x64   | win32-x64-msvc | candidate; evidence pending |

### Linux requirements

The `linux-x64-gnu` prebuild requires **x64 and glibc >= 2.28**. It is built
in a glibc 2.28 container (`manylinux_2_28`) and `build-prebuilds.yml` fails
the build if the addon needs any `GLIBC_` symbol version above
`GLIBC_FLOOR` (2.28). CI also loads the prebuilt addon on Debian 12 (glibc
2.36). Examples that meet the floor: Debian 10 and newer (including the
Debian 12 base of the official `oven/bun` images), Ubuntu 20.04 and newer,
RHEL / Rocky / AlmaLinux 8 and newer, Amazon Linux 2023.

The C library ships for the same targets, as `webtransport-c-<target>.tar.gz` with
`linux-x64` and the same floor ([C_API.md](C_API.md)).

Not shipped in 1.0: musl (Alpine) and linux-arm64. Distributions older than
glibc 2.28 (CentOS 7, Ubuntu 18.04) are unsupported.

### Native targets and unsupported platforms

The native addon ships for exactly these targets (the `prebuilds/` file is
`webtransport-native.<target>.node`):

| Target           | Platform                 |
|------------------|--------------------------|
| `darwin-arm64`   | macOS on Apple silicon   |
| `darwin-x64`     | macOS on Intel           |
| `linux-x64-gnu`  | Linux x64, glibc >= 2.28 |
| `win32-x64-msvc` | Windows x64              |

Not shipped in 1.0: `linux-arm64`, `win32-arm64`, and musl (Alpine). The
package's `os` and `cpu` fields are independent lists, so they cannot exclude
`linux-arm64` or `win32-arm64` while admitting `darwin-arm64`; the install
can succeed on those platforms. The package also does not declare `libc`:
npm treats an undetectable libc as a mismatch and refuses the install on macOS
and Windows when `libc: ["glibc"]` is set, so the loader is the guard instead.

On such a platform, the first use of the native API (for example
`createServer` or `connect` from the root entry) throws a `WebTransportError`
with code `E_INTERNAL`. The message starts with `Native addon not loaded:
unsupported platform <platform>-<arch>`, names the supported targets above and
points to this document. Importing the root entry itself does not throw, and
the `/wasm`, `/portable` and `/sink-reader` entry points never load the native
addon, so they stay importable.

The loader tries the package's own prebuild first. The repository development
directory (`crates/native`) is only searched when the module runs from the
repository itself, outside any `node_modules` directory. Setting
`WEBTRANSPORT_NATIVE_ADDON_PATH` loads exactly that file and fails, without
falling back, if it cannot be loaded.

A process (or worker thread) loads the addon from one file only. Two copies
loaded from different paths crash the process, each bringing its own native
allocator, so once one copy is loaded a second copy of the package that
resolves the addon to another path does not load it: its native API throws
`Native addon not loaded`, with a candidate error that starts `another copy of
the native addon is already loaded in this process from <path>`. Install the
package once, or point every copy at the same file with
`WEBTRANSPORT_NATIVE_ADDON_PATH`. Separate worker threads are not checked
against each other.

## Node-API

- Addon is built with napi-rs (Node-API). Avoid unstable N-API features.
- Runtime portability is provided through Node-API loading in Bun, Node, and Deno.
- **Native engine:** a fork of `wtransport` 0.7.1 (`0.7.1-zerortt-qpack.1`,
  rev `c1888a89` of `vmeansdev/wtransport`) built from the vendored copy in
  `vendor/wtransport-fork/`. Pre-1.0, single-maintainer — see `SUPPORT.md` and
  `docs/FORK_MAINTENANCE.md`.
- **quinn-proto (both engines):** 0.11.19 with receive and send datagram-drop counters,
  close-packet delivery, connection-credit sharing and duplicate-reset handling.
  [Patch ledger](../vendor/quinn-proto-fork/VENDORED.md)

## WASM backend (`@webtransport-bun/webtransport/wasm`)

The wasm backend (quinn-proto + rustls compiled to `wasm32-unknown-unknown`)
has its own environment matrix, orthogonal to the prebuild table above.

**Semver:** the names `/wasm` exports and the behavior documented for them are
under semver, as the root entry point's are. The engine internals it also
exports (the raw `WasmModule` ABI, the `WasmSession`/`WasmStream` constructors
and their handle fields, `WasmTransportManager` beyond `close()`,
`metricsSnapshot()` and `setLog()`, `unwrap()`, and the helpers listed in `docs/SPEC.md`,
"Experimental surfaces") are `@experimental` and may change in a minor
release. Separately, `docs/release-status.json` labels `/wasm` `candidate`
until its release claims pass: that is a statement about release evidence, not
permission to break documented names.

**CI scope:** the multi-OS/bun matrix excludes `packages/webtransport/test/wasm/`
(every `wasm-*.test.ts` and `webtransport-like.test.ts`) by design, so a missing `crates/wasm/pkg` cannot
skip-green. The ubuntu `wasm` job runs every `wasm-*.test.ts` and
`webtransport-like.test.ts` (the `packages/webtransport/test/wasm/`
directory in `bun run test:wasm`, with a count guard of at least 22);
`wasm-native-interop.test.ts` also runs on its own through
`bun run test:wasm:interop`. The same Linux job exercises the full suite with Bun 1.5.0.
The coverage workflow builds both WASM artifacts before running the package
suite with Bun 1.5.0 and collecting LCOV. See
`docs/release-status.json` → `support.scopeLimits`.

| Scenario | Environment | Status |
|----------|-------------|--------|
| Server inside the browser | Chromium Isolated Web App with `direct-sockets` and `cross-origin-isolated` permissions | implemented and exercised by `iwa.yml`; release claim `iwa-direct-sockets` **pending** in `docs/release-status.json` |
| Server inside the browser | Normal web page, Firefox, Safari | **not possible** — Direct Sockets is IWA/Chromium-only |
| Server in Bun (wasm instead of native addon) | `Bun.udpSocket` transport | implemented and locally tested; release evidence pending |
| Client (wasm) → native server | Bun/Node host, real UDP | implemented and locally tested; release evidence pending |
| Chrome's native `WebTransport` client → wasm server | configured Chromium lanes | automated locally and in `iwa.yml` / `playwright.wasm.config.ts`; release claim `chromium-wasm-interop` **pending** |
| Custom transport | anything implementing `UdpTransport` | implemented — the core is sans-IO; consumer-specific support is not claimed |

Constraints that apply regardless of environment:

- **Certificates**: browser clients pin via `serverCertificateHashes`, which
  requires ECDSA P-256 and validity ≤ 14 days. `generateCert` enforces both.
  Certificate rotation (and hash redistribution to clients) is the consumer's
  responsibility. You can use the `WasmCertRotator` helper class to automatically 
  generate new certificates ahead of expiry so your server can update its endpoints
  without downtime. The helper backdates the certificate's start by one hour
  for clock skew and measures its deadline from the certificate's expiry.
  The renewal margin is one quarter of the effective lifetime, capped at
  two days. For a 14-day certificate the first rotation is therefore about
  287 hours after issuance, with 48 hours remaining. For a one-day
  certificate it is about 17 hours after issuance, with six hours remaining.
- **Host glue**: the consumer supplies packet I/O; the wasm transport manager
  drives timers. Shipped adapters cover Direct Sockets
  (`DirectSocketsUdpTransport`) and in-memory testing (`InMemoryRelay`); there
  is no exported Bun adapter, so under Bun you wrap `Bun.udpSocket` yourself
  (see `docs/GETTING_STARTED.md`).
- **API surface**: connection/stream handles stay `u32` and sizes stay `f64`.
  Session demux uses `u64`/`bigint` (`session_id` on WtEvent and session-scoped
  APIs); consumers must accept BigInt for those fields.
- **Unsupported options fail loudly**: options that are not yet supported on
  wasm fail with stable errors (never silently ignored). Coupled 1.0 requires
  facade parity (`wasm-facade-parity`) so W3C-shaped options converge with the
  native surface where feasible — see `docs/PARITY_MATRIX.md` and
  `docs/WASM_PROTOCOL_SCOPE.md`.
- **Browsers as clients of the wasm server:** CI runs the same checks in
  Chromium, Firefox, Playwright's WebKit, and the Safari, Firefox and Chrome
  installed on the macOS runner (`tools/interop/WASM_INTEROP.md`). Only the Chromium run
  is release evidence.
- **Firefox and stream credit:** Firefox never resolves a
  `createUnidirectionalStream()` or `createBidirectionalStream()` call that
  had to wait for QUIC stream credit, even after the server has sent the
  credit and Firefox has acknowledged it. A second call on the same session
  succeeds at once. It shows when a page opens streams faster than the server
  returns credit (about a hundred in flight, or a burst past the stream-open
  rate limit), and more often on a busy machine. It is a Firefox bug, seen
  with Firefox 159 and 161 against both the native and the wasm server; a
  page that must be robust should put a timeout on the call and make it
  again.
- **Protocol bar:** dynamic QPACK, multi-session, and 0-RTT are coupled 1.0
  requirements (`wasm-dynamic-qpack`, `wasm-multi-session`, `wasm-0rtt`). All
  three are implemented; their release claims are **pending** in
  `docs/release-status.json`, which is bound to no candidate (defaults remain
  Chromium-safe: QPACK capacity 0, `enable0Rtt` false). `wasm-facade-parity`
  is likewise implemented with its release claim pending (pooling,
  waitUntilAvailable, quinn getStats, CC factories, sendOrder scheduler,
  durable ticket hosts, metrics, live TLS/SNI, log/debug, WasmServerSession).
  Async plug-and-play `createServer` / `createIwaServer` on
  `@webtransport-bun/webtransport/wasm` is available for Chromium IWA + Direct
  Sockets (candidate; not interchangeable with root native sync `createServer`).
  Normal webpages / Firefox / Safari remain impossible.
- **IWA packaging**: the canonical `/.well-known/manifest.webmanifest`,
  signed Web Bundle installation via Chromium's developer-mode
  `--install-isolated-web-app-from-file` switch, unsigned source bundle, and
  Direct Sockets execution are exercised by `.github/workflows/iwa.yml`. The
  job fails unless the page proves the exact `browser-iwa-direct-sockets`
  identity and writes evidence bound to the candidate commit plus both the
  signed and unsigned bundle digests. Manual installation remains available
  for development; see `examples/webtransport-wasm-iwa/README.md`.
