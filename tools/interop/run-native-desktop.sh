#!/usr/bin/env bash
# macOS release runner. Never replace the runner's installed browser.
set -euo pipefail
case "$1" in
  chrome|safari|firefox) exec bun tools/interop/native-browser.ts "$1" ;;
  edge)
    app="Microsoft Edge"
    url=https://msedge.sf.dl.delivery.mp.microsoft.com/filestreamingservice/files/fbca0922-9e63-4dc1-8060-76d4e588a8ff/MicrosoftEdge-159.0.4402.55.dmg
    sha=d4ef1b3b42b9fc2a25e9868b32887b09c7fc3c09d6f25b771ce7ea12f342b43a ;;
  opera)
    app=Opera
    url=https://get.geo.opera.com/pub/opera/desktop/142.0.6098.32/mac/Opera_142.0.6098.32_Setup.dmg
    sha=8ccba3b1cf16e0068272d06e2cba449d06685e92d6431b722618571b7ab2faa3 ;;
  brave)
    app="Brave Browser"
    url=https://updates-cdn.bravesoftware.com/sparkle/Brave-Browser/stable-arm64/201.63/Brave-Browser-arm64.dmg
    sha=c883f0bc39661af4e8827a171c568a5fcb23d5343bb968e041765253a9992791 ;;
  *) exit 2 ;;
esac
dir=$(mktemp -d)
trap 'hdiutil detach "$dir/mount" >/dev/null 2>&1 || true; if ! mount | grep -Fq " on $dir/mount "; then rm -rf "$dir"; fi' EXIT
curl -fsSL --retry 2 --max-time 100 "$url" -o "$dir/browser.dmg"
echo "$sha  $dir/browser.dmg" | shasum -a 256 -c -
hdiutil attach -nobrowse -readonly -mountpoint "$dir/mount" "$dir/browser.dmg"
ditto "$dir/mount/$app.app" "$dir/$app.app"
BROWSER_BINARY="$dir/$app.app/Contents/MacOS/$app" bun tools/interop/native-browser.ts "$1"
