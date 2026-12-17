#!/usr/bin/env sh
# Rollback drill (read-only): check that a known-good release can be restored.
#
# It downloads the GitHub release assets and verifies SHA256SUMS, checks that
# the target version is actually on npm, compares the npm tarball integrity
# with the release .tgz asset when one is attached, and prints the commands a
# maintainer would run for a real rollback. It never mutates npm or GitHub:
# no publish, no dist-tag, no deprecate. The npm calls are anonymous `npm view`.
#
# Usage: ./scripts/rollback-drill.sh [--no-npm | --npm-only] <release_tag> [<bad_version>]
#   --no-npm    offline for npm: skip every registry check
#   --npm-only  skip the release asset download and checksum verification
#   <bad_version>  npm version to deprecate in the printed commands (placeholder if omitted)
# Requires: gh CLI (or curl fallback, GITHUB_REPOSITORY for the repo), npm unless --no-npm.
set -eu

CHECK_NPM=1
CHECK_ASSETS=1
while [ $# -gt 0 ]; do
  case "$1" in
    --no-npm) CHECK_NPM=0; shift ;;
    --npm-only) CHECK_ASSETS=0; shift ;;
    --) shift; break ;;
    -*) echo "ERROR: unknown option $1" >&2; exit 2 ;;
    *) break ;;
  esac
done
if [ "$CHECK_NPM" = 0 ] && [ "$CHECK_ASSETS" = 0 ]; then
  echo "ERROR: --no-npm and --npm-only leave nothing to check" >&2
  exit 2
fi

TARGET="${1:?Usage: $0 [--no-npm | --npm-only] <release_tag> [<bad_version>]}"
BAD_VERSION="${2:-<bad-version>}"
BAD_VERSION="${BAD_VERSION#v}"
REPO="${GITHUB_REPOSITORY:-vmeansdev/webtransport-bun}"
PKG="${NPM_PACKAGE:-@webtransport-bun/webtransport}"
NETWORK_TIMEOUT="${DRILL_TIMEOUT_SECONDS:-120}"

# Validate the complete value rather than one matching line from operator input.
valid_tag() {
  case "$1" in *[!A-Za-z0-9.-]*) return 1 ;; esac
  printf '%s\n' "$1" | awk '
    !/^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z][0-9A-Za-z.-]*)?$/ { exit 1 }
    sub(/^[^-]+-/, "") {
      n=split($0, parts, "[.]")
      for (i=1; i<=n; ++i) if (!length(parts[i]) || parts[i] ~ /^0[0-9]+$/) exit 1
    }'
}
if ! valid_tag "$TARGET"; then
  echo "ERROR: release tag must look like v1.2.3 or v1.2.3-rc.1" >&2
  exit 2
fi
if [ "$#" -gt 1 ]; then
  if ! valid_tag "v$BAD_VERSION" || [ "$#" -gt 2 ] || [ "$TARGET" = "v$BAD_VERSION" ]; then
    echo "ERROR: supply one distinct bad version" >&2
    exit 2
  fi
fi
VER_NPM="${TARGET#v}"

# mktemp -d returns an absolute path, so the trap still resolves after the cd below.
TEMP_ROOT="$(cd "${TMPDIR:-/tmp}" && pwd -P)"
DIR="$(mktemp -d "$TEMP_ROOT/rollback-drill.XXXXXX")"
cleanup() {
  if [ -n "${DIR:-}" ] && [ -d "$DIR" ]; then
    rm -rf -- "$DIR"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Run a command with an upper time bound when a timeout binary exists.
bounded() {
  if command -v timeout >/dev/null 2>&1; then
    timeout "$NETWORK_TIMEOUT" "$@"
  elif command -v gtimeout >/dev/null 2>&1; then
    gtimeout "$NETWORK_TIMEOUT" "$@"
  else
    "$@"
  fi
}

# Anonymous registry reads: an empty userconfig keeps any local npm token out.
: > "$DIR/npmrc"
npm_view() {
  bounded npm view --userconfig "$DIR/npmrc" --registry https://registry.npmjs.org/ \
    --fetch-timeout=15000 --fetch-retries=1 "$@"
}

NPM_TARBALL_INTEGRITY=""
if [ "$CHECK_NPM" = 1 ]; then
  if ! command -v npm >/dev/null 2>&1; then
    echo "ERROR: npm not found; install it or pass --no-npm to skip the registry checks" >&2
    exit 1
  fi
  echo "Checking npm for ${PKG}@${VER_NPM}..."
  if ! FOUND="$(npm_view "${PKG}@${VER_NPM}" version 2>/dev/null)" || [ "$FOUND" != "$VER_NPM" ]; then
    echo "ERROR: ${PKG}@${VER_NPM} is not published on npm; it cannot be a rollback target." >&2
    echo "       GitHub pre-releases (for example v1.0.0-rc.N) are not on npm unless they were approved there." >&2
    exit 1
  fi
  if ! NPM_TARBALL_INTEGRITY="$(npm_view "${PKG}@${VER_NPM}" dist.integrity 2>/dev/null)"; then
    NPM_TARBALL_INTEGRITY=""
  fi
  echo "  found ${VER_NPM} (integrity: ${NPM_TARBALL_INTEGRITY:-unavailable})"
  echo "  current dist-tags:"
  if ! tags="$(npm_view "$PKG" dist-tags --json 2>/dev/null)" || [ -z "$tags" ]; then
    echo "ERROR: could not read current npm dist-tags" >&2
    exit 1
  fi
  printf '%s\n' "$tags" | sed 's/^/    /'
fi

if [ "$CHECK_ASSETS" = 1 ]; then
  cd "$DIR"
  TGZ="webtransport-bun-webtransport-${VER_NPM}.tgz"
  if command -v gh >/dev/null 2>&1; then
    bounded gh release download "$TARGET" --repo "$REPO" --dir "$DIR"
  else
    echo "Downloading via curl (gh not found)..."
    BASE="https://github.com/${REPO}/releases/download/${TARGET}"
    for f in webtransport-native.darwin-arm64.node webtransport-native.darwin-x64.node webtransport-native.linux-x64-gnu.node webtransport-native.win32-x64-msvc.node SHA256SUMS "$TGZ"; do
      code="$(curl -sSL --max-time "$NETWORK_TIMEOUT" -o "$f" -w '%{http_code}' "${BASE}/${f}")"
      if [ "$code" = 404 ] && [ "$f" != SHA256SUMS ]; then
        rm -f "$f"
        continue
      fi
      if [ "$code" != 200 ]; then
        echo "ERROR: release asset download failed for $f (HTTP $code)" >&2
        exit 1
      fi
    done
  fi

  if [ ! -f SHA256SUMS ]; then
    echo "ERROR: SHA256SUMS not found in release $TARGET. Releases before combined checksum support may not have it." >&2
    exit 1
  fi

  echo "Verifying checksums (SHA256SUMS covers the .node prebuilds only)..."
  checked="$(awk '
    length($1)!=64 || $1 !~ /^[0-9a-f]+$/ || NF!=2 || $2 !~ /^[A-Za-z0-9_-][A-Za-z0-9._-]*\.node$/ || seen[$2]++ { exit 1 }
    END { if (!NR) exit 1; print NR }' SHA256SUMS)" || { echo "ERROR: invalid prebuild checksum list" >&2; exit 1; }
  actual=0
  for binary in ./*.node; do
    [ -f "$binary" ] || continue
    actual=$((actual + 1))
  done
  if [ "$checked" != "$actual" ]; then
    echo "ERROR: SHA256SUMS must cover every downloaded prebuild" >&2
    exit 1
  fi
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -c SHA256SUMS
  else
    sha256sum -c SHA256SUMS
  fi

  if [ "$CHECK_NPM" = 1 ]; then
    selected=""
    for archive in ./*.tgz; do
      [ -f "$archive" ] || continue
      if [ -n "$selected" ]; then
        echo "ERROR: ambiguous rollback tarball set" >&2
        exit 1
      fi
      selected="$archive"
    done
    if [ -n "$selected" ]; then TGZ="$selected"; fi
  fi
  if [ "$CHECK_NPM" = 0 ]; then
    echo "npm checks skipped (--no-npm): tarball integrity not compared."
  elif [ ! -f "$TGZ" ]; then
    echo "No ${TGZ} asset on release ${TARGET}: tarball integrity comparison skipped."
  elif [ -z "$NPM_TARBALL_INTEGRITY" ]; then
    echo "ERROR: npm reported no dist.integrity for ${PKG}@${VER_NPM}; cannot compare the tarball." >&2
    exit 1
  else
    LOCAL_INTEGRITY="sha512-$(openssl dgst -sha512 -binary "$TGZ" | openssl base64 -A)"
    if [ "$LOCAL_INTEGRITY" != "$NPM_TARBALL_INTEGRITY" ]; then
      echo "ERROR: ${TGZ} does not match the npm tarball." >&2
      echo "  release asset: $LOCAL_INTEGRITY" >&2
      echo "  npm registry:  $NPM_TARBALL_INTEGRITY" >&2
      exit 1
    fi
    echo "Tarball integrity: release ${TGZ} matches npm (${NPM_TARBALL_INTEGRITY})."
  fi
fi

echo ""
echo "=== Rollback runbook ==="
echo "Target: $TARGET (npm ${VER_NPM})"
echo ""
echo "Operator action: instruct users to pin to the known-good version:"
echo "  bun add ${PKG}@${VER_NPM}"
echo ""
echo "DRY RUN: the drill did not run any of the following. A maintainer runs them,"
echo "in this order, for a real rollback (needs an npm login with publish rights):"
case "$BAD_VERSION" in
  '<bad-version>') DIST_TAG='<latest for a bad stable release, next for a bad RC>' ;;
  *-*) DIST_TAG=next ;;
  *) DIST_TAG=latest ;;
esac
echo "  npm dist-tag add ${PKG}@${VER_NPM} $DIST_TAG"
echo "  npm deprecate \"${PKG}@${BAD_VERSION}\" \"<message: what is broken, upgrade or pin to ${VER_NPM}>\""
echo "  then add a note to the GitHub release of ${BAD_VERSION}"
echo ""
if [ "$CHECK_ASSETS" = 1 ] && [ "$CHECK_NPM" = 1 ]; then
  echo "Validation: ${VER_NPM} is on npm and the release assets verified OK."
elif [ "$CHECK_ASSETS" = 1 ]; then
  echo "Validation: release assets verified OK (npm not checked)."
else
  echo "Validation: ${VER_NPM} is on npm (release assets not checked)."
fi
