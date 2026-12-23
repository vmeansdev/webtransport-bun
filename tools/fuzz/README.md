# Fuzzing / parser robustness

The wasm backend's hand-rolled QUIC/H3/QPACK parsers are the attacker-facing
surface, so they are exercised two ways.

## Always-on robustness fuzzing (runs in `cargo test` / CI)

Deterministic, dependency-free property tests feed hundreds of thousands of
random **and** structured-adversarial byte sequences to every hand-rolled
parser and assert none panics (a panic in wasm aborts and poisons the whole
endpoint registry). These run on stable in the normal test suite — no nightly,
no separate job:

- `crates/wasm/src/h3.rs`: `parsers_never_panic_on_random_input` (200k inputs
  across `varint::decode`, `qpack_int_decode`, `parse_settings`,
  `decode_literal_headers`, `unwrap_datagram`) and
  `parsers_never_panic_on_structured_adversarial_input` (maximal varints,
  all-continuation QPACK integers, truncations).
- `crates/wasm/src/endpoint_tests/frames_qpack.rs` (the endpoint's test module):
  `decode_frame_header_never_panics_on_random_input` (100k inputs) plus the
  oversized-frame and QPACK-overflow regression tests.

## Deep fuzzing (cargo-fuzz, pinned release toolchain)

Release fuzzing now runs through `tools/fuzz/release-smoke.ts` using
`rustup run 1.100.1 ...` as declared in `.github/release-toolchain.json`. The
runner requires `cargo-fuzz` plus `llvm-symbolizer` (pinned toolchain
`llvm-tools-preview` when present, otherwise PATH / Homebrew LLVM) so crash
artifacts stay symbolized and actionable. Invocations use `--fuzz-dir .` and
`--sanitizer none` because this directory *is* the fuzz package and the pinned
stable toolchain cannot build with AddressSanitizer.

## JS boundary

Lifecycle property tests (close while writing, reset storms) plus the Bun-side
`WASM event decoder property harness` live under
`packages/webtransport/test/`.

## Release smoke gate

Task 14 promotes fuzzing from a README-only follow-up into an explicit release
gate:

- `bun run fuzz:release-smoke` checks the nine fixed seeds under
  `tools/fuzz/corpora/` before exercising their targets. A successful CI job
  uploads the corpora alongside the validated JSON report. Local crash files
  are written under `.release-evidence/fuzz/crashes/`.
- The cargo-fuzz targets cover H3 frames, QPACK/Huffman decoding, DER metadata
  parsing, the client certificate pin policy (14-day validity window and
  P-256/ECDSA-SHA256 gating, with the verification time fuzzed alongside the
  DER), HandleAllocator boundaries, WtEndpoint event dispatch, event encoding,
  and governor boundary arithmetic.
- The stable property-test step covers the hand-rolled H3/QPACK parser tests
  plus the Bun-side `packages/webtransport/test/wasm/limits/wasm-limits.test.ts` decoder
  harness.
- When `cargo-fuzz` or `llvm-symbolizer` is missing for the pinned release
  toolchain, the smoke runner fails with an artifacted tooling blocker instead
  of silently claiming fuzz coverage.
- Every spawned command has an outer watchdog. The report records its arguments,
  exit status, timeout and original output byte counts in `commandResults`.
  Successful libFuzzer runs retain their final duration and numeric execution
  statistics. Failure diagnostics retain the command output. Both workflows
  scan the public report before uploading it.

Artifacts default to `.release-evidence/fuzz/release-smoke.json`.

## The C interface

`bun scripts/fuzz-c-api.ts` builds `crates/ffi/fuzz/calls.c` with libFuzzer against an
instrumented static library. It needs a clang with libFuzzer: Apple's has none, so on a Mac pass
`CC=$(brew --prefix llvm)/bin/clang`. A failing input is kept in `.scratch/c-fuzz`; pass its path
to run it alone.
