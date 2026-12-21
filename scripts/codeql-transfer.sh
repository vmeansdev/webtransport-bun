#!/usr/bin/env bash
# Transfer only the finalized Rust database between jobs of this workflow run.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${GITHUB_SHA:?}" "${CODEQL_VERSION:?}"
db="$RUNNER_TEMP/codeql_databases"
archive="$RUNNER_TEMP/rust-db.tar.zst"
fail() { echo "$1" >&2; exit 1; }
finalized() {
  test -s "$1" || fail "missing database metadata"
  if grep -q '^inProgress:' "$1"; then
    fail "unfinished database"
  elif [[ $? != 1 ]]; then
    fail "unreadable database metadata"
  fi
}
case "$1" in
  pack)
    finalized "$db/rust/codeql-database.yml"
    tar -C "$db" -cf - rust | zstd -T0 -1 -o "$archive"
    echo "digest=$(sha256sum "$archive" | cut -d' ' -f1)" >> "$GITHUB_OUTPUT"
    echo "revision=$GITHUB_SHA" >> "$GITHUB_OUTPUT"
    echo "version=$CODEQL_VERSION" >> "$GITHUB_OUTPUT"
    ;;
  restore)
    test "$GITHUB_SHA" = "${REVISION:-}" || fail "wrong transfer revision"
    test "$CODEQL_VERSION" = "${VERSION:-}" || fail "wrong transfer version"
    [[ "${DIGEST:-}" =~ ^[0-9a-f]{64}$ ]] || fail "invalid transfer digest"
    test -s "$archive" || fail "missing transfer archive"
    echo "$DIGEST  $archive" | sha256sum --check - || fail "transfer checksum mismatch"
    # Keep init's current cluster configuration. Replace its empty Rust DB only.
    stage=$(mktemp -d "$RUNNER_TEMP/db.XXXXXXXX")
    tar --zstd -C "$stage" -xf "$archive"
    finalized "$stage/rust/codeql-database.yml"
    mv "$db/rust" "$stage/empty"
    mv "$stage/rust" "$db/rust"
    ;;
  *) exit 2 ;;
esac
