#!/usr/bin/env bash
# Run in tools/interop after the frozen Playwright install.
set -euo pipefail
export LC_ALL=C
scripts=${BASH_SOURCE[0]%/*}
test "$(bun run playwright --version)" = "Version 1.65.2"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# Capture the dependency request from the pinned CLI without giving the
# package manager elevated access or executing any CLI-generated strings.
cat >"$work/apt-get" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
mkdir "$WT_APT_CAPTURE/once" || { touch "$WT_APT_CAPTURE/duplicate"; exit 1; }
[[ $1 == install && $2 == -s && $3 == --no-install-recommends && $# -gt 3 ]]
shift 3
for pkg in "$@"; do
  [[ $pkg =~ ^[a-z0-9][a-z0-9+.-]+$ ]] || exit 2
done
printf '%s\n' "$@" | sort >"$WT_APT_CAPTURE/request"
STUB
chmod +x "$work/apt-get"
WT_APT_CAPTURE="$work" PATH="$work:$PATH" bun run playwright install-deps --dry-run firefox
test ! -e "$work/duplicate"
test -s "$work/request"
cmp "$scripts/firefox-ubuntu-packages.txt" "$work/request"
bash "$scripts/install-wasm-ubuntu.sh" firefox
while IFS= read -r pkg; do
  if [[ $(dpkg-query -W -f='${Status}' "$pkg") != 'install ok installed' ]]; then
    echo "Missing Firefox dependency $pkg" >&2
    exit 1
  fi
done <"$work/request"
