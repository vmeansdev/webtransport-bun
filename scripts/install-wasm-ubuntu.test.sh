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
elif [[ "$name" == "$FAIL" ]]; then exit 4
elif [[ "$name" == wasm-ld && "$FAIL" != empty ]]; then printf 'wasm' >"${!#}"
fi
STUB
chmod +x "$root/stub"
for t in sudo clang llvm-ar wasm-ld;do ln -s "$root/stub" "$root/bin/$t";done
run_setup() {
  PATH="$root/bin" /bin/bash "$root/setup" "$@"
}
for FAIL in sources update install no-clang no-llvm-ar no-wasm-ld clang llvm-ar wasm-ld empty; do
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
