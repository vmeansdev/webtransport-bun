#!/usr/bin/env bash
# Ubuntu 24.04 hosted runners also configure third-party feeds unrelated
# to these Ubuntu packages. Scope both APT operations to the signed archive.
set -euo pipefail
sources=/etc/apt/sources.list.d/ubuntu.sources
if [[ ! -s "$sources" ]]; then
  echo "Missing Ubuntu archive configuration at $sources" >&2
  exit 1
fi
packages=(clang lld llvm)
wasm=true
case "${1-}" in
  '') ;;
  xvfb) packages+=(xvfb) ;;
  g6) wasm=false; packages=(--no-install-recommends clang libbpf-dev) ;;
  symbolizer) wasm=false; packages=(llvm) ;;
  firefox)
    wasm=false
    packages=(--no-install-recommends)
    while IFS= read -r pkg; do
      [[ "$pkg" =~ ^[a-z0-9][a-z0-9+.-]+$ ]] || exit 2
      packages+=("$pkg")
    done <"${BASH_SOURCE[0]%/*}/firefox-ubuntu-packages.txt"
    ;;
  *) exit 2 ;;
esac
if [[ $wasm == true ]]; then : "${GITHUB_ENV:?missing environment file}"; fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/empty"
apt=(sudo apt-get -o "Dir::Etc::sourcelist=$sources" -o "Dir::Etc::sourceparts=$work/empty"
  -o Acquire::Retries=2 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15
  -o APT::Update::Error-Mode=any)
"${apt[@]}" update
"${apt[@]}" install -y "${packages[@]}"
if [[ $wasm == false ]]; then exit 0; fi
resolve_tool() {
  local bin
  bin=$(type -P "$1") || { echo "Missing $1" >&2; return 1; }
  [[ "$bin" == /* && -x "$bin" ]] || return 1
  printf '%s\n' "$bin"
}
cc=$(resolve_tool clang)
ar=$(resolve_tool llvm-ar)
ld=$(resolve_tool wasm-ld)
printf 'int probe(void) { return 42; }\n' >"$work/probe.c"
"$cc" --target=wasm32-unknown-unknown -c "$work/probe.c" -o "$work/probe.o"
"$ar" rcs "$work/libprobe.a" "$work/probe.o"
"$ld" --no-entry --export=probe "$work/libprobe.a" -o "$work/probe.wasm"
test -s "$work/probe.wasm"
printf 'CC_wasm32_unknown_unknown=%s\nAR_wasm32_unknown_unknown=%s\n' "$cc" "$ar" >>"$GITHUB_ENV"
