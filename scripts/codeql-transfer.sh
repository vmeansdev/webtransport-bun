#!/usr/bin/env bash
# Transfer only the finalized Rust database between jobs of this workflow run.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${GITHUB_SHA:?}" "${CODEQL_VERSION:?}"
db="$RUNNER_TEMP/codeql_databases"
archive="$RUNNER_TEMP/rust-db.tar.zst"
case "$1" in
  pack)
    test -s "$db/rust/codeql-database.yml"
    ! grep -q '^inProgress:' "$db/rust/codeql-database.yml" || exit 1
    tar -C "$db" -cf - rust | zstd -T0 -1 -o "$archive"
    echo "digest=$(sha256sum "$archive" | cut -d' ' -f1)" >> "$GITHUB_OUTPUT"
    echo "revision=$GITHUB_SHA" >> "$GITHUB_OUTPUT"
    echo "version=$CODEQL_VERSION" >> "$GITHUB_OUTPUT"
    ;;
  restore)
    test "$GITHUB_SHA" = "${REVISION:?}"
    test "$CODEQL_VERSION" = "${VERSION:?}"
    [[ "${DIGEST:?}" =~ ^[0-9a-f]{64}$ ]]
    echo "$DIGEST  $archive" | sha256sum --check -
    # Keep init's current cluster configuration. Replace its empty Rust DB only.
    stage=$(mktemp -d "$RUNNER_TEMP/db.XXXXXXXX")
    tar --zstd -C "$stage" -xf "$archive"
    test -s "$stage/rust/codeql-database.yml"
    ! grep -q '^inProgress:' "$stage/rust/codeql-database.yml" || exit 1
    mv "$db/rust" "$stage/empty"
    mv "$stage/rust" "$db/rust"
    ;;
  *) exit 2 ;;
esac
