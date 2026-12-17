#!/usr/bin/env bash
# Refuse tracked campaign/evidence material. Release and benchmark evidence,
# agent planning scratch and session transcripts are produced locally or by
# workflows and stored outside this repository; none of it may be committed.
#
# Checks every path in the index (`git ls-files`, so files staged for the
# next commit are included). With --stdin, checks newline-separated paths
# from stdin instead (used by the tests).
#
# Refused:
#   .release-evidence/**  .bench-evidence/**  .scratch/**  docs/superpowers/**
#   any *.jsonl outside a test-fixture directory (a path segment named
#   test, tests, testdata, fixtures or __fixtures__)
set -euo pipefail

# Match raw index names before escaping them for display. Git's default
# line output quotes some names, hiding both directory prefixes and suffixes.
list_paths() {
  if [ "${1:-}" = "--stdin" ]; then
    tr '\n' '\0'
  else
    repo_root="$(git rev-parse --show-toplevel)" || return 1
    git -C "$repo_root" ls-files -z
  fi
}

check_paths() {
  count=0
  examples=()
  while IFS= read -r -d '' path || [ -n "$path" ]; do
    case "$path" in
      .release-evidence/*|.bench-evidence/*|.scratch/*|docs/superpowers/*) ;;
      *.jsonl)
        case "/$path" in
          */test/*|*/tests/*|*/testdata/*|*/fixtures/*|*/__fixtures__/*) continue ;;
        esac ;;
      *) continue ;;
    esac
    count=$((count + 1))
    if [ "$count" -le 50 ]; then
      case "$path" in
        *[[:cntrl:]]*) printf -v path '%q' "$path" ;;
      esac
      examples+=("$path")
    fi
  done
  if [ "$count" -gt 0 ]; then
    echo "check-tracked-hygiene: $count tracked path(s) are campaign/evidence material that must stay out of the repository:" >&2
    printf '  %s\n' "${examples[@]}" >&2
    if [ "$count" -gt 50 ]; then
      echo "  ... ($((count - 50)) more)" >&2
    fi
    echo "Attach evidence to the candidate pre-release with scripts/release-evidence.ts (see docs/RELEASE_CHECKLIST.md) and remove these with 'git rm --cached'." >&2
    return 1
  fi
}

list_paths "${1:-}" | check_paths
echo "check-tracked-hygiene: ok"
