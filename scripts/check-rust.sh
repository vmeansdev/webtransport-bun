#!/usr/bin/env bash
# Local Rust gate: the checks an agent must pass before it reports Rust work
# done, matching the CI Rust steps. Run it as `bun run check:rust`.
#   fmt --check (root and wasm), clippy -D warnings (workspace all targets,
#   wasm all targets with default and all features, wasm32 library), the Rust
#   lint policy gate and the fast repository gates.
set -euo pipefail
cd "$(dirname "$0")/.."

step() {
  echo "[check:rust] $*"
  "$@"
}

# ring's C code needs a clang that targets wasm32 for the wasm32 clippy pass.
if [ -z "${CC_wasm32_unknown_unknown:-}" ]; then
  for dir in /opt/homebrew/opt/llvm /usr/local/opt/llvm $(ls -d /opt/homebrew/opt/llvm@* 2>/dev/null | sort -t@ -k2 -n -r); do
    if [ -x "$dir/bin/clang" ] && [ -x "$dir/bin/llvm-ar" ]; then
      export CC_wasm32_unknown_unknown="$dir/bin/clang" AR_wasm32_unknown_unknown="$dir/bin/llvm-ar"
      break
    fi
  done
fi

WASM=(--manifest-path crates/wasm/Cargo.toml)
step cargo fmt --all --check
step cargo fmt "${WASM[@]}" --all --check
step bun scripts/check-rust-lints.ts
step cargo clippy --locked --workspace --all-targets -- -D warnings
step cargo clippy --locked "${WASM[@]}" --all-targets -- -D warnings
step cargo clippy --locked "${WASM[@]}" --all-targets --all-features -- -D warnings
step cargo clippy --locked "${WASM[@]}" --lib --target wasm32-unknown-unknown -- -D warnings
step bun scripts/check-structure.ts
step bun scripts/check-core-deps.ts
step bun scripts/check-bounded-waits.ts
step bun scripts/check-doc-truth.ts
step bun scripts/check-test-contracts.ts
step bun scripts/check-actions-pinned.ts
step bash scripts/check-tracked-hygiene.sh
echo "[check:rust] all Rust gates passed"
