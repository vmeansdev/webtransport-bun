#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"

# Deps (rcgen/quinn) need rustc >= 1.88. Resolve the exact release toolchain
# from the repository policy instead of following the mutable `stable` alias.
POLICY_PATH="../../.github/release-toolchain.json"
if command -v bun >/dev/null 2>&1; then
  JS_EVAL=(bun -e)
elif command -v node >/dev/null 2>&1; then
  JS_EVAL=(node -e)
else
  echo "build-wasm: Bun or Node is required to read $POLICY_PATH" >&2
  exit 1
fi
POLICY_VERSIONS="$("${JS_EVAL[@]}" 'const p = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")); const exact = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/; if (!Array.isArray(p.rust) || p.rust.length !== 1 || !exact.test(p.rust[0]) || !Array.isArray(p.wasmBindgen) || p.wasmBindgen.length !== 1 || !exact.test(p.wasmBindgen[0])) process.exit(2); process.stdout.write(`${p.rust[0]}\t${p.wasmBindgen[0]}`);' "$POLICY_PATH")"
IFS=$'\t' read -r RELEASE_RUST_TOOLCHAIN EXPECTED_WB_VERSION <<< "$POLICY_VERSIONS"
if [[ ! "$RELEASE_RUST_TOOLCHAIN" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
   [[ ! "$EXPECTED_WB_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "build-wasm: invalid exact Rust or wasm-bindgen toolchain in $POLICY_PATH" >&2
  exit 1
fi
export RUSTUP_TOOLCHAIN="$RELEASE_RUST_TOOLCHAIN"

# Git Bash / MSYS / Cygwin: rustup and Windows PATHs report drive-rooted
# C:\ or C:/ paths that bash cannot stat or exec. Convert only through a
# real cygpath after rejecting drive-relative (C:foo) and ordinary relative
# paths, and keep both forms: the /c/... shell path for PATH and exec, the
# cygpath -m Windows path for native consumers like cargo reading RUSTC.
case "$(uname -s 2>/dev/null || true)" in
  MINGW* | MSYS* | CYGWIN*)
    CYGPATH_BIN="$(command -v cygpath || true)"
    if [ -z "$CYGPATH_BIN" ]; then
      echo "build-wasm: MSYS/Cygwin shells need cygpath to resolve drive-rooted tool paths" >&2
      exit 1
    fi ;;
  *) CYGPATH_BIN="" ;;
esac
to_shell_path() { # <path> <name> -> drive/POSIX-absolute path usable by this shell
  local raw="$1" name="$2" shell_path
  if [ -z "$CYGPATH_BIN" ]; then
    printf '%s\n' "$raw"
    return 0
  fi
  if [ -z "$raw" ]; then
    return 0
  fi
  case "$raw" in
    [A-Za-z]:[/\\]*) ;;
    [A-Za-z]:*)
      echo "build-wasm: $name path is drive-relative, got $raw" >&2
      return 1 ;;
    /*) ;;
    *)
      echo "build-wasm: $name path must be absolute, got $raw" >&2
      return 1 ;;
  esac
  if ! shell_path="$("$CYGPATH_BIN" -u -- "$raw" 2>/dev/null)"; then
    echo "build-wasm: cygpath could not convert $name path $raw" >&2
    return 1
  fi
  if [ -z "$shell_path" ]; then
    echo "build-wasm: cygpath returned no shell path for $name ($raw)" >&2
    return 1
  fi
  case "$shell_path" in
    /*) ;;
    *)
      echo "build-wasm: converted $name path is not absolute, got $shell_path" >&2
      return 1 ;;
  esac
  printf '%s\n' "$shell_path"
}
to_windows_path() { # <shell path> <name> -> Windows form verified to identify the same file
  local shell_path="$1" name="$2" win_path back_path
  if [ -z "$CYGPATH_BIN" ]; then
    printf '%s\n' "$shell_path"
    return 0
  fi
  if [ -z "$shell_path" ]; then
    return 0
  fi
  if ! win_path="$("$CYGPATH_BIN" -m -- "$shell_path" 2>/dev/null)"; then
    echo "build-wasm: cygpath could not produce a Windows path for $name ($shell_path)" >&2
    return 1
  fi
  if [ -z "$win_path" ]; then
    echo "build-wasm: cygpath returned an empty Windows path for $name ($shell_path)" >&2
    return 1
  fi
  case "$win_path" in
    [A-Za-z]:[/\\]*) ;;
    *)
      echo "build-wasm: Windows $name path is not drive-rooted, got $win_path" >&2
      return 1 ;;
  esac
  if ! back_path="$("$CYGPATH_BIN" -u -- "$win_path" 2>/dev/null)"; then
    echo "build-wasm: cygpath could not re-check Windows $name path $win_path" >&2
    return 1
  fi
  if [ "$back_path" != "$shell_path" ]; then
    echo "build-wasm: Windows $name path $win_path does not identify the same file as $shell_path" >&2
    return 1
  fi
  printf '%s\n' "$win_path"
}

# A Homebrew rustc ahead of rustup on PATH selected the wrong rustc/sysroot
# even via `rustup run VERSION cargo`. Resolve absolute rustc/cargo/rustdoc
# for the pinned toolchain, verify every version with token-exact matching
# before any cargo metadata/clean/build below, and bind PATH plus explicit
# RUSTC/RUSTDOC for every scoped subprocess; wrappers like sccache are kept
# and receive the selected compiler.
require_exact_tool() { # <path> <name>
  local tool_path="$1" tool_name="$2" tool_version_output tool_version_line
  if [ -z "$tool_path" ] || [ ! -x "$tool_path" ]; then
    echo "build-wasm: $tool_name for Rust $RELEASE_RUST_TOOLCHAIN not found; install it" >&2
    return 1
  fi
  case "$tool_path" in
    /*) ;;
    *)
      echo "build-wasm: $tool_name path must be absolute, got $tool_path" >&2
      return 1 ;;
  esac
  # Check the exit status of the full --version call BEFORE parsing its
  # first line; a `| head -n 1` pipeline reports head's status and would let
  # a failing tool with plausible output slip through under set -e.
  if ! tool_version_output="$("$tool_path" --version 2>/dev/null)"; then
    echo "build-wasm: $tool_name at $tool_path --version exited nonzero" >&2
    return 1
  fi
  tool_version_line="${tool_version_output%%$'\n'*}"
  case "$tool_version_line" in
    "$tool_name $RELEASE_RUST_TOOLCHAIN "*) return 0 ;;
    *)
      echo "build-wasm: $tool_name version mismatch: expected $RELEASE_RUST_TOOLCHAIN, got ${tool_version_line:-unknown}" >&2
      return 1 ;;
  esac
}
if command -v rustup >/dev/null 2>&1; then
  RUSTUP_BIN="$(command -v rustup)"
  RUSTUP_VERSION_OUTPUT=""
  if ! RUSTUP_VERSION_OUTPUT="$("$RUSTUP_BIN" --version 2>/dev/null)"; then
    echo "build-wasm: rustup at $RUSTUP_BIN --version exited nonzero" >&2
    exit 1
  fi
  RUSTUP_VERSION_LINE="${RUSTUP_VERSION_OUTPUT%%$'\n'*}"
  case "$RUSTUP_VERSION_LINE" in
    rustup\ [0-9]*.[0-9]*.[0-9]*) ;;
    *)
      echo "build-wasm: rustup at $RUSTUP_BIN is not usable (rustup --version did not report a rustup version)" >&2
      exit 1 ;;
  esac
  RUSTC_ABS="$("$RUSTUP_BIN" which --toolchain "$RELEASE_RUST_TOOLCHAIN" rustc 2>/dev/null)" || RUSTC_ABS=""
  CARGO_ABS="$("$RUSTUP_BIN" which --toolchain "$RELEASE_RUST_TOOLCHAIN" cargo 2>/dev/null)" || CARGO_ABS=""
  RUSTDOC_ABS="$("$RUSTUP_BIN" which --toolchain "$RELEASE_RUST_TOOLCHAIN" rustdoc 2>/dev/null)" || RUSTDOC_ABS=""
  RUSTC_ABS="$(to_shell_path "$RUSTC_ABS" rustc)" || exit 1
  CARGO_ABS="$(to_shell_path "$CARGO_ABS" cargo)" || exit 1
  RUSTDOC_ABS="$(to_shell_path "$RUSTDOC_ABS" rustdoc)" || exit 1
  require_exact_tool "$RUSTC_ABS" rustc || exit 1
  require_exact_tool "$CARGO_ABS" cargo || exit 1
  require_exact_tool "$RUSTDOC_ABS" rustdoc || exit 1
  RUSTC_WIN="$(to_windows_path "$RUSTC_ABS" rustc)" || exit 1
  RUSTDOC_WIN="$(to_windows_path "$RUSTDOC_ABS" rustdoc)" || exit 1
  export RUSTC="$RUSTC_WIN" RUSTDOC="$RUSTDOC_WIN"
  PATH="$(dirname "$CARGO_ABS"):$PATH"
  export PATH
  CARGO=("$CARGO_ABS")
else
  # Non-rustup WASM builds must carry absolute, exact-version rustc, cargo
  # and rustdoc, and prove the wasm32 target really compiles; there is no
  # rustup target list to trust.
  RUSTC_ABS="$(command -v rustc || true)"
  CARGO_ABS="$(command -v cargo || true)"
  RUSTDOC_ABS="$(command -v rustdoc || true)"
  RUSTC_ABS="$(to_shell_path "$RUSTC_ABS" rustc)" || exit 1
  CARGO_ABS="$(to_shell_path "$CARGO_ABS" cargo)" || exit 1
  RUSTDOC_ABS="$(to_shell_path "$RUSTDOC_ABS" rustdoc)" || exit 1
  require_exact_tool "$RUSTC_ABS" rustc || exit 1
  require_exact_tool "$CARGO_ABS" cargo || exit 1
  require_exact_tool "$RUSTDOC_ABS" rustdoc || exit 1
  RUSTC_WIN="$(to_windows_path "$RUSTC_ABS" rustc)" || exit 1
  RUSTDOC_WIN="$(to_windows_path "$RUSTDOC_ABS" rustdoc)" || exit 1
  export RUSTC="$RUSTC_WIN" RUSTDOC="$RUSTDOC_WIN"
  WASM_PROBE_DIR="$(mktemp -d)"
  trap 'rm -rf "$WASM_PROBE_DIR"' EXIT
  printf 'pub fn probe() {}\n' > "$WASM_PROBE_DIR/probe.rs"
  if ! "$RUSTC_ABS" --edition 2021 --crate-type rlib --target wasm32-unknown-unknown --emit=metadata --out-dir "$WASM_PROBE_DIR" "$WASM_PROBE_DIR/probe.rs" >/dev/null 2>&1; then
    echo "build-wasm: rustc $RELEASE_RUST_TOOLCHAIN cannot compile a probe for wasm32-unknown-unknown; install the wasm32-unknown-unknown target" >&2
    exit 1
  fi
  CARGO=("$CARGO_ABS")
fi

# wasm32 C deps (ring) need a clang that can target wasm32 and an llvm-ar:
# the system ar (macOS) writes archives without a wasm symbol index, so the
# linker silently drops ring's C objects and the module ends up importing
# them from "env". Respect caller-provided env (CI sets both); otherwise use
# the first Homebrew LLVM (unversioned, then llvm@NN newest first) or clang on
# PATH that has a matching llvm-ar and passes a wasm32 compile probe.
wasm_cc_works() {
  [ -x "$1" ] && [ -x "$2" ] &&
    printf 'int f(void) { return 0; }\n' |
      "$1" --target=wasm32-unknown-unknown -x c -c - -o /dev/null >/dev/null 2>&1
}

find_wasm_cc() {
  local prefix dir clang_path
  for prefix in ${HOMEBREW_PREFIX:+"$HOMEBREW_PREFIX"} /opt/homebrew /usr/local; do
    for dir in "$prefix/opt/llvm" $(ls -d "$prefix"/opt/llvm@* 2>/dev/null | sort -t@ -k2 -n -r); do
      if wasm_cc_works "$dir/bin/clang" "$dir/bin/llvm-ar"; then
        WASM_CC="$dir/bin/clang" WASM_AR="$dir/bin/llvm-ar"
        return 0
      fi
    done
  done
  clang_path="$(command -v clang || true)"
  if [ -n "$clang_path" ]; then
    for WASM_AR in "$(dirname "$clang_path")/llvm-ar" "$(command -v llvm-ar || true)"; do
      if wasm_cc_works "$clang_path" "$WASM_AR"; then
        WASM_CC="$clang_path"
        return 0
      fi
    done
  fi
  return 1
}

if [ -z "${CC_wasm32_unknown_unknown:-}" ]; then
  if find_wasm_cc; then
    export CC_wasm32_unknown_unknown="$WASM_CC"
    export AR_wasm32_unknown_unknown="${AR_wasm32_unknown_unknown:-$WASM_AR}"
  else
    echo "build-wasm: no clang with the wasm32 target plus llvm-ar found (macOS: brew install llvm); set CC_wasm32_unknown_unknown and AR_wasm32_unknown_unknown" >&2
  fi
fi

# Fail fast with actionable errors instead of deep inside cargo/ring — this
# script also runs from `npm publish` (prepublishOnly), where a missing wasm
# toolchain would otherwise surface as an inscrutable build failure.
if ! "${CARGO[@]}" --version >/dev/null 2>&1; then
  echo "build-wasm: no working cargo for Rust $RELEASE_RUST_TOOLCHAIN. Install rustup + 'rustup toolchain install $RELEASE_RUST_TOOLCHAIN'." >&2
  exit 1
fi
if ! rustup target list --installed --toolchain "$RELEASE_RUST_TOOLCHAIN" 2>/dev/null | grep -q wasm32-unknown-unknown; then
  if command -v rustup >/dev/null 2>&1; then
    echo "build-wasm: adding wasm32-unknown-unknown target" >&2
    rustup target add --toolchain "$RELEASE_RUST_TOOLCHAIN" wasm32-unknown-unknown
  fi
fi
if ! command -v wasm-bindgen >/dev/null 2>&1; then
  echo "build-wasm: wasm-bindgen-cli missing. Install: cargo install wasm-bindgen-cli --version $EXPECTED_WB_VERSION --locked" >&2
  exit 1
fi
# SEC-010: Verify wasm-bindgen CLI version matches the expected crate version
# to avoid subtly broken bindings from a mismatched CLI.
ACTUAL_WB_VERSION="$(wasm-bindgen --version 2>/dev/null | awk '{print $2}')"
if [ "$ACTUAL_WB_VERSION" != "$EXPECTED_WB_VERSION" ]; then
  echo "build-wasm: wasm-bindgen version mismatch: expected $EXPECTED_WB_VERSION, got ${ACTUAL_WB_VERSION:-unknown}. Install: cargo install wasm-bindgen-cli --version $EXPECTED_WB_VERSION --locked" >&2
  exit 1
fi

# The `pkg` (test) build enables the accept-any client so the wasm test suite
# can dial without pinning. The shipped `dist`/`web` builds do NOT — the
# accept-any code is compiled out, so a production artifact cannot skip cert
# verification.
MODE="${1:-pkg}"
# A target dir outside this checkout (build.target-dir, CARGO_TARGET_DIR) may
# be shared with other checkouts. Cargo fingerprints this crate by its path
# relative to the workspace, which is the same in every checkout, so a checkout
# whose sources are older than another checkout's last build counts as fresh
# and would ship that checkout's module. Recompile this crate then; its
# dependencies stay cached. A target dir inside the checkout is this
# checkout's alone and keeps cargo's incremental build.
TARGET_OUTSIDE_CHECKOUT="$("${CARGO[@]}" metadata --format-version 1 --no-deps |
  "${JS_EVAL[@]}" 'const fs = require("fs"), path = require("path"); const real = (p) => (fs.existsSync(p) ? fs.realpathSync(p) : p); const target = JSON.parse(fs.readFileSync(0, "utf8")).target_directory; const rel = path.relative(real(process.argv[1]), real(target)); process.stdout.write(rel.startsWith("..") || path.isAbsolute(rel) ? "1" : "0");' "$(cd ../.. && pwd)")"
if [ "$TARGET_OUTSIDE_CHECKOUT" = "1" ]; then
  "${CARGO[@]}" clean --release --target wasm32-unknown-unknown -p webtransport-wasm
fi
if [ "$MODE" = "pkg" ]; then
  "${CARGO[@]}" build --release --target wasm32-unknown-unknown --features dev-insecure
else
  # Production/dist: never enable dev-insecure. Set wt_ship_production so a
  # mistaken --features dev-insecure becomes a compile_error (inert under
  # cargo test --all-features, which does not set this cfg).
  export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--cfg wt_ship_production"
  "${CARGO[@]}" build --release --target wasm32-unknown-unknown
fi
# The target dir follows CARGO_TARGET_DIR and any .cargo/config.toml
# build.target-dir, so ask cargo instead of assuming ./target.
TARGET_DIR="$("${CARGO[@]}" metadata --format-version 1 --no-deps |
  "${JS_EVAL[@]}" 'process.stdout.write(JSON.parse(require("fs").readFileSync(0, "utf8")).target_directory)')"
WASM="$TARGET_DIR/wasm32-unknown-unknown/release/webtransport_wasm.wasm"

# A module that still imports from "env" has unresolved C symbols (ring was
# compiled or archived with the wrong toolchain); its glue would fail to load
# with "Cannot find package 'env'", so refuse to ship it.
ENV_IMPORTS="$("${JS_EVAL[@]}" 'const m = new WebAssembly.Module(require("fs").readFileSync(process.argv[1])); process.stdout.write(WebAssembly.Module.imports(m).filter((i) => i.module === "env").map((i) => i.name).join(" "));' "$WASM")"
if [ -n "$ENV_IMPORTS" ]; then
  read -r -a env_symbols <<< "$ENV_IMPORTS"
  echo "build-wasm: $WASM has ${#env_symbols[@]} unresolved \"env\" imports (first: ${env_symbols[*]:0:5})." >&2
  echo "build-wasm: ring's C objects were not linked; build them with an LLVM clang and llvm-ar by setting CC_wasm32_unknown_unknown and AR_wasm32_unknown_unknown (macOS: brew install llvm), then rebuild." >&2
  exit 1
fi

# Modes: pkg (default) -> crates/wasm/pkg for tests; web -> the IWA example's
# vendor dir; dist -> the npm package's shipped wasm-dist/{node,web}.
case "$MODE" in
  pkg)
    wasm-bindgen "$WASM" --out-dir pkg --target nodejs --out-name webtransport_wasm
    echo "[build-wasm] done -> pkg/"
    ;;
  web)
    wasm-bindgen "$WASM" --out-dir ../../examples/webtransport-wasm-iwa/vendor \
      --target web --out-name webtransport_wasm
    echo "[build-wasm] done -> examples/webtransport-wasm-iwa/vendor/"
    ;;
  dist)
    wasm-bindgen "$WASM" --out-dir ../../packages/webtransport/wasm-dist/node \
      --target nodejs --out-name webtransport_wasm
    wasm-bindgen "$WASM" --out-dir ../../packages/webtransport/wasm-dist/web \
      --target web --out-name webtransport_wasm
    # Scope nodejs glue as CommonJS under the package's root `"type": "module"`.
    printf '%s\n' '{"private":true,"type":"commonjs"}' \
      > ../../packages/webtransport/wasm-dist/node/package.json
    # Provenance marker (eventWireVersion 4 = session_id, SessionClosed tag 9
    # with the peer's close reason, SessionDraining tag 10, StreamFinished
    # tag 11).
    cat > ../../packages/webtransport/wasm-dist/PRODUCTION_BUILD.json <<'EOF'
{
  "schemaVersion": 1,
  "profile": "release",
  "devInsecure": false,
  "targets": ["nodejs", "web"],
  "eventWireVersion": 4
}
EOF
    echo "[build-wasm] done -> packages/webtransport/wasm-dist/{node,web}"
    ;;
  *)
    echo "usage: build-wasm.sh [pkg|web|dist]" >&2
    exit 2
    ;;
esac
