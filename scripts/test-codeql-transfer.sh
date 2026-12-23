#!/usr/bin/env bash
set -euo pipefail
export RUNNER_TEMP="$(mktemp -d)"
trap 'rm -rf -- "$RUNNER_TEMP"' EXIT
export GITHUB_OUTPUT="$RUNNER_TEMP/out" GITHUB_SHA=fixture CODEQL_VERSION=fixture-cli
db="$RUNNER_TEMP/codeql_databases/rust"
mkdir -p "$db"
reject() {
  if bash scripts/codeql-transfer.sh "$1" >"$RUNNER_TEMP/log" 2>&1; then
    echo "unexpected success: $2" >&2
    exit 1
  fi
  grep -Fxq "$2" "$RUNNER_TEMP/log" || { cat "$RUNNER_TEMP/log" >&2; exit 1; }
  if [[ $1 == restore ]]; then
    cmp "$RUNNER_TEMP/placeholder" "$db/sample"
  else
    test ! -e "$RUNNER_TEMP/rust-db.tar.zst"
    test ! -s "$GITHUB_OUTPUT"
  fi
}
reject pack "missing database metadata"
printf 'primaryLanguage: rust\ninProgress: true\n' > "$db/codeql-database.yml"
reject pack "unfinished database"
echo 'primaryLanguage: rust' > "$db/codeql-database.yml"
printf 'original\n\n' > "$RUNNER_TEMP/original"
cp "$RUNNER_TEMP/original" "$db/sample"
bash scripts/codeql-transfer.sh pack >"$RUNNER_TEMP/pack.log" 2>&1 || { cat "$RUNNER_TEMP/pack.log" >&2; exit 1; }
REVISION=$(sed -n 's/^revision=//p' "$GITHUB_OUTPUT")
VERSION=$(sed -n 's/^version=//p' "$GITHUB_OUTPUT")
[[ "$REVISION" == "$GITHUB_SHA" ]] || { echo "transfer producer did not emit the checkout revision" >&2; exit 1; }
[[ "$VERSION" == "$CODEQL_VERSION" ]] || { echo "transfer producer did not emit the CodeQL version" >&2; exit 1; }
export REVISION VERSION
DIGEST=$(sed -n 's/^digest=//p' "$GITHUB_OUTPUT")
export DIGEST
echo placeholder > "$RUNNER_TEMP/placeholder"
cp "$RUNNER_TEMP/placeholder" "$db/sample"
REVISION=wrong reject restore "wrong transfer revision"
VERSION=wrong reject restore "wrong transfer version"
DIGEST="" reject restore "invalid transfer digest"
DIGEST=$(printf '%064d' 0) reject restore "transfer checksum mismatch"
bash scripts/codeql-transfer.sh restore
cmp "$RUNNER_TEMP/original" "$db/sample"
cp "$RUNNER_TEMP/placeholder" "$db/sample"
rm "$RUNNER_TEMP/rust-db.tar.zst"
reject restore "missing transfer archive"
