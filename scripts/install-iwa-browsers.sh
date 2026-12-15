#!/usr/bin/env bash
# Playwright installs Chrome Beta via a nested sudo shell. Scope its APT
# refresh to signed Ubuntu feeds for the duration of this hosted step.
set -euo pipefail
sources=/etc/apt/sources.list.d/ubuntu.sources
test -s "$sources"
# Chrome's postinst creates a .sources file in this directory.
parts=$(sudo mktemp -d /var/tmp/wt-browser-XXXXXXXX)
config=
cleanup() {
  if [[ -n "$config" ]]; then sudo rm -f -- "$config"; fi
  sudo rm -rf -- "$parts"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
config=$(sudo mktemp /etc/apt/apt.conf.d/99wtbrowserXXXXXXXX)
sudo tee "$config" >/dev/null <<CONFIG
Dir::Etc::sourcelist "$sources";
Dir::Etc::sourceparts "$parts";
Acquire::Retries "2";
Acquire::http::Timeout "15";
Acquire::https::Timeout "15";
APT::Update::Error-Mode "any";
CONFIG
effective=$(sudo apt-config dump)
grep -Fxq "Dir::Etc::sourcelist \"$sources\";" <<<"$effective"
grep -Fxq "Dir::Etc::sourceparts \"$parts\";" <<<"$effective"
grep -Fxq 'APT::Update::Error-Mode "any";' <<<"$effective"
timeout 5m bun run playwright install chromium chrome-beta
