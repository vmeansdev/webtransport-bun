#!/usr/bin/env bash
set -euo pipefail
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export GITHUB_ENV="$root/env" LOG="$root/log"
mkdir "$root/bin"
for tool in mkdir mktemp rm; do ln -s "$(command -v "$tool")" "$root/bin/$tool"; done
sed "s|^sources=.*|sources=$root/ubuntu.sources|" scripts/install-wasm-ubuntu.sh >"$root/setup"
cat >"$root/stub" <<'STUB'
#!/bin/bash
set -eu
name=${0##*/}
echo "$name $*" >>"$LOG"
if [[ $name == sudo ]]; then
  [[ "$*" == "apt-get "* && "$*" == *"Dir::Etc::sourcelist="*"/ubuntu.sources "* && "$*" == *"Dir::Etc::sourceparts="*"/empty "* && "$*" == *"APT::Update::Error-Mode=any"* ]]
  [[ "$*" != *" $FAIL"* ]] || exit 3
elif [[ $name == clang ]]; then
  [[ $1 == --target=wasm32-unknown-unknown && $2 == -c && -s $3 && $4 == -o ]]
  printf 'object' >"$5"
elif [[ $name == llvm-ar ]]; then
  [[ $1 == rcs && -s $3 ]]
  printf 'archive' >"$2"
elif [[ $name == wasm-ld ]]; then
  [[ $1 == --no-entry && $2 == --export=probe && $4 == -o ]]
  if [[ ! -s $3 || $3 != */libprobe.a ]]; then
    echo "linker did not receive the generated probe archive" >&2
    exit 1
  fi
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
  if [[ $FAIL == update ]];then ! grep -q ' install ' "$LOG" || exit 1;fi
  if [[ $FAIL == no-* ]]; then ln -s "$root/stub" "$root/bin/${FAIL#no-}"; fi
done
export FAIL=none
: >"$GITHUB_ENV"
run_setup xvfb
grep -q 'install -y clang lld llvm xvfb' "$LOG"
grep -q 'clang --target=wasm32-unknown-unknown' "$LOG"
grep -q 'llvm-ar rcs' "$LOG"
grep -q 'wasm-ld --no-entry --export=probe' "$LOG"
grep -Fxq "CC_wasm32_unknown_unknown=$root/bin/clang" "$GITHUB_ENV"
grep -Fxq "AR_wasm32_unknown_unknown=$root/bin/llvm-ar" "$GITHUB_ENV"
