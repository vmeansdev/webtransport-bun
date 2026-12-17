#!/usr/bin/env bash
set -euo pipefail
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
scripts=${BASH_SOURCE[0]%/*}
cp "$scripts"/{firefox-ubuntu-packages.txt,verify-firefox-ubuntu.sh} "$root/"
export FIXTURE=$root
echo 'test "$1" = firefox && touch "$FIXTURE/installed"' >"$root/install-wasm-ubuntu.sh"
cat >"$root/bun" <<'STUB'
#!/usr/bin/env bash
set -eu
if [[ $3 == --version ]];then
  if [[ $CASE == version ]];then echo "Version 1.65.1";else echo "Version 1.65.2";fi
  exit
fi
[[ "$*" == "run playwright install-deps --dry-run firefox" ]]
[[ $(command -v apt-get) == "$WT_APT_CAPTURE/apt-get" ]]
case $CASE in
  missing) exit 0 ;;
  failed-before) exit 1 ;;
  bad-args) apt-get update; exit ;;
esac
list=(); while IFS= read -r line;do list+=("$line");done <"$FIXTURE/firefox-ubuntu-packages.txt"
if [[ $CASE == drift ]];then list+=(extra);fi
apt-get install -s --no-install-recommends "${list[@]}"
if [[ $CASE == failed ]]; then exit 1; fi
if [[ $CASE == duplicate ]];then apt-get install -s --no-install-recommends "${list[@]}" || true;fi
STUB
cat >"$root/dpkg-query" <<'STUB'
#!/usr/bin/env bash
[[ $CASE != uninstalled || $3 != xvfb ]] || exit 1
echo 'install ok installed'
STUB
chmod +x "$root/bun" "$root/dpkg-query"
for CASE in version missing failed-before failed bad-args drift duplicate uninstalled success; do
  rm -f "$root/installed"
  if PATH="$root:$PATH" CASE="$CASE" bash "$root/verify-firefox-ubuntu.sh" >"$root/log" 2>&1; then
    test "$CASE" = success || { echo "unexpected Firefox plan success: $CASE" >&2; exit 1; }
  else
    test "$CASE" != success || { cat "$root/log";exit 1; }
  fi
  case $CASE in
    success|uninstalled) test -f "$root/installed" ;;
    *) test ! -f "$root/installed" ;;
  esac
done
