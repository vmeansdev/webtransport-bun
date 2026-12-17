#!/usr/bin/env bash
set -euo pipefail
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export GITHUB_ENV="$root/env" LOG="$root/log" ARCHIVE_SOURCE="$root/ubuntu.sources"
mkdir "$root/bin"
for tool in mkdir mktemp rm; do ln -s "$(command -v "$tool")" "$root/bin/$tool"; done
sed "s|^sources=.*|sources=$root/ubuntu.sources|" scripts/install-wasm-ubuntu.sh >"$root/setup"
cat >"$root/stub" <<'STUB'
#!/bin/bash
set -eu
name=${0##*/}
echo "$name $*" >>"$LOG"
if [[ $name == sudo ]]; then
  [[ $1 == apt-get && $2 == -o && $3 == "Dir::Etc::sourcelist=$ARCHIVE_SOURCE" ]]
  [[ $4 == -o && $5 == Dir::Etc::sourceparts=*/empty && -d ${5#*=} ]]
  [[ $6 == -o && $7 == Acquire::Retries=2 && $8 == -o && $9 == Acquire::http::Timeout=15 ]]
  [[ ${10} == -o && ${11} == Acquire::https::Timeout=15 && ${12} == -o && ${13} == APT::Update::Error-Mode=any ]]
  [[ ${*:14} == update || ${*:14} == 'install -y clang lld llvm' || ${*:14} == 'install -y clang lld llvm xvfb' ]]
  [[ "$*" != *" $FAIL"* ]] || exit 3
elif [[ $name == clang ]]; then
  [[ $1 == --target=wasm32-unknown-unknown && $2 == -c && -s $3 && $4 == -o ]]
  [[ $3 == */probe.c && $5 == "${3%/*}/probe.o" ]]
  printf 'object' >"$5"
elif [[ $name == llvm-ar ]]; then
  [[ $1 == rcs && $3 == */probe.o && $(<"$3") == object && $2 == "${3%/*}/libprobe.a" ]]
  printf 'archive' >"$2"
elif [[ $name == wasm-ld ]]; then
  [[ $1 == --no-entry && $2 == --export=probe && $4 == -o ]]
  if [[ ! -s $3 || $3 != */libprobe.a ]]; then
    echo "linker did not receive the generated probe archive" >&2
    exit 1
  fi
  [[ $(<"$3") == archive && $5 == "${3%/*}/probe.wasm" ]]
  case $FAIL in
    absent) ;;
    empty) : >"$5" ;;
    *) printf 'wasm' >"$5" ;;
  esac
fi
# A failed tool can leave a nonempty output behind.
if [[ $name == "$FAIL" ]]; then exit 4; fi
STUB
chmod +x "$root/stub"
for t in sudo clang llvm-ar wasm-ld;do ln -s "$root/stub" "$root/bin/$t";done
run_setup() {
  PATH="$root/bin" /bin/bash "$root/setup" "$@"
}
for FAIL in sources update install no-clang no-llvm-ar no-wasm-ld clang llvm-ar wasm-ld empty absent; do
  export FAIL
  echo sentinel >"$GITHUB_ENV"
  : >"$LOG"
  if [[ $FAIL == no-* ]]; then rm "$root/bin/${FAIL#no-}"; fi
  if run_setup 2>"$root/error"; then echo "unexpected pass $FAIL" >&2;exit 1;fi
  [[ $(cat "$GITHUB_ENV") == sentinel ]]
  if [[ $FAIL == sources ]]; then test ! -s "$LOG"; echo fixture >"$root/ubuntu.sources";fi
  case $FAIL in
    sources) grep -Fxq "Missing Ubuntu archive configuration at $ARCHIVE_SOURCE" "$root/error" ;;
    update) [[ $(wc -l <"$LOG") -eq 1 ]]; grep -q ' update$' "$LOG" ;;
    install) [[ $(wc -l <"$LOG") -eq 2 ]]; grep -q ' install -y clang lld llvm$' "$LOG" ;;
    no-*) grep -Fxq "Missing ${FAIL#no-}" "$root/error" ;;
    clang|llvm-ar|wasm-ld) [[ $(tail -n1 "$LOG") == "$FAIL "* ]] ;;
    absent|empty) [[ $(tail -n1 "$LOG") == 'wasm-ld '* ]] ;;
  esac
  if [[ $FAIL == no-* ]]; then ln -s "$root/stub" "$root/bin/${FAIL#no-}"; fi
done
export FAIL=none
: >"$LOG"
: >"$GITHUB_ENV"
run_setup xvfb
grep -q 'install -y clang lld llvm xvfb' "$LOG"
grep -q 'clang --target=wasm32-unknown-unknown' "$LOG"
grep -q 'llvm-ar rcs' "$LOG"
grep -q 'wasm-ld --no-entry --export=probe' "$LOG"
grep -Fxq "CC_wasm32_unknown_unknown=$root/bin/clang" "$GITHUB_ENV"
grep -Fxq "AR_wasm32_unknown_unknown=$root/bin/llvm-ar" "$GITHUB_ENV"
printf 'CC_wasm32_unknown_unknown=%s\nAR_wasm32_unknown_unknown=%s\n' "$root/bin/clang" "$root/bin/llvm-ar" > "$root/expected"
cmp "$root/expected" "$GITHUB_ENV"
