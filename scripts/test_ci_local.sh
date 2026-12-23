#!/usr/bin/env bash
set -euo pipefail

export WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN=1
export WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN=1
export WEBTRANSPORT_SUPPRESS_READY_REJECTION_WARN=1
export WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS=1
RUST_VERSION="$(
  node -e "const fs=require('node:fs'); const policy=JSON.parse(fs.readFileSync('.github/release-toolchain.json','utf8')); if (!Array.isArray(policy.rust) || policy.rust.length === 0) throw new Error('missing rust release toolchain'); process.stdout.write(String(policy.rust[0]));"
)"
RUST_TOOLCHAIN="$(
  rustup toolchain list | awk -v version="$RUST_VERSION" '$1 == version || index($1, version "-") == 1 { print $1; exit }'
)"
if [ -z "$RUST_TOOLCHAIN" ]; then
  RUST_TOOLCHAIN="$RUST_VERSION"
fi
export RUSTUP_TOOLCHAIN="$RUST_TOOLCHAIN"

echo "[ci-local] cargo fmt --check"
cargo +"$RUST_TOOLCHAIN" fmt --check

echo "[ci-local] cargo clippy"
cargo +"$RUST_TOOLCHAIN" clippy --locked --workspace --all-targets -- -D warnings

echo "[ci-local] cargo test --workspace"
cargo +"$RUST_TOOLCHAIN" test --workspace

CARGO_AUDIT_VERSION="$(
  node -e "const fs=require('node:fs'); const policy=JSON.parse(fs.readFileSync('.github/release-toolchain.json','utf8')); if (!Array.isArray(policy.cargoAudit) || policy.cargoAudit.length === 0) throw new Error('missing cargo-audit release version'); process.stdout.write(String(policy.cargoAudit[0]));"
)"
if ! cargo audit --version 2>/dev/null | grep -q "cargo-audit $CARGO_AUDIT_VERSION"; then
  echo "[ci-local] install cargo-audit $CARGO_AUDIT_VERSION"
  cargo install cargo-audit --locked --version "$CARGO_AUDIT_VERSION"
fi

# The vendored forks are their own workspaces; the step above does not reach them.
echo "[ci-local] cargo test (vendored wtransport fork)"
cargo +"$RUST_TOOLCHAIN" test --manifest-path vendor/wtransport-fork/Cargo.toml -p wtransport --features dangerous-configuration,self-signed,quinn

echo "[ci-local] cargo test (vendored quinn-proto fork)"
cargo +"$RUST_TOOLCHAIN" test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml

echo "[ci-local] cargo audit"
cargo +"$RUST_TOOLCHAIN" audit
cargo +"$RUST_TOOLCHAIN" audit --file crates/wasm/Cargo.lock

echo "[ci-local] install deps"
bun install --frozen-lockfile

echo "[ci-local] build native addon"
rustup run "$RUST_TOOLCHAIN" bun run build:native

echo "[ci-local] typecheck"
bun run typecheck

echo "[ci-local] bounded waits"
bun scripts/check-bounded-waits.ts

echo "[ci-local] api surface"
bun scripts/check-api-surface.ts

echo "[ci-local] structural lint"
bun scripts/check-structure.ts
bun scripts/check-core-deps.ts

echo "[ci-local] unit tests (fresh process x${WEBTRANSPORT_COLD_LOOP_COUNT:-10})"
bun run test:packages:cold-loop

echo "[ci-local] parity"
bun run test:parity

echo "[ci-local] flake guard (critical suites x3)"
for i in 1 2 3; do
  echo "[ci-local] run:$i acceptance P3-10"
  bun test packages/webtransport/test/native/hardening/acceptance.test.ts -t "P3-10: moderate load completes without panic"
  echo "[ci-local] run:$i backpressure P1.2"
  bun test packages/webtransport/test/native/session/backpressure.test.ts -t "backpressure counters exist and have correct shape"
done

echo "[ci-local] load-addon"
bun run test:load-addon

echo "[ci-local] load-scale-addon"
LOAD_SCALE_SESSIONS=200 LOAD_SCALE_DURATION=30 bun run test:load-scale-addon

echo "[ci-local] load-profiles-addon"
bun run test:load-profiles-addon

echo "[ci-local] interop (fresh process x${WEBTRANSPORT_COLD_LOOP_COUNT:-10})"
bun run test:interop

# The WASM engine is a separate crate and a separate server: none of the steps
# above build or exercise it, and only a real browser catches wire behaviour
# our own client tolerates.
echo "[ci-local] wasm crate tests"
cargo +"$RUST_TOOLCHAIN" test --manifest-path crates/wasm/Cargo.toml

echo "[ci-local] wasm suite (builds pkg + dist)"
WEBTRANSPORT_REQUIRE_WASM=1 bun run test:wasm

echo "[ci-local] wasm native interop"
WEBTRANSPORT_REQUIRE_WASM=1 bun run test:wasm:interop

echo "[ci-local] interop (Chromium -> wasm server)"
bun run test:interop:wasm-server

echo "[ci-local] completed"
