#!/usr/bin/env bash
set -euo pipefail
export RUNNER_TEMP="$(mktemp -d)"
trap 'rm -rf -- "$RUNNER_TEMP"' EXIT
export GITHUB_OUTPUT="$RUNNER_TEMP/out" GITHUB_SHA=fixture CODEQL_VERSION=fixture-cli
db="$RUNNER_TEMP/codeql_databases/rust"
mkdir -p "$db"
reject() {
  if bash scripts/codeql-transfer.sh "$1" >/dev/null 2>&1; then
    echo "unexpected success: $2" >&2
    exit 1
  fi
}
echo 'inProgress: true' > "$db/codeql-database.yml"
reject pack unfinished
echo 'primaryLanguage: rust' > "$db/codeql-database.yml"
echo original > "$db/sample"
bash scripts/codeql-transfer.sh pack
export REVISION=fixture VERSION=fixture-cli
DIGEST=$(sed -n 's/^digest=//p' "$GITHUB_OUTPUT")
export DIGEST
echo placeholder > "$db/sample"
REVISION=wrong reject restore revision
VERSION=wrong reject restore version
DIGEST="" reject restore missing
DIGEST=$(printf '%064d' 0) reject restore checksum
test "$(cat "$db/sample")" = placeholder
bash scripts/codeql-transfer.sh restore
test "$(cat "$db/sample")" = original
rm "$RUNNER_TEMP/rust-db.tar.zst"
reject restore absent
