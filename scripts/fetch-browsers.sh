#!/usr/bin/env bash
# Downloads the browsers the web tests drive (tests/web-driver) into $TACO_BROWSERS, default
# ~/.cache/taco-browsers: Chrome for Testing (Apache-2.0 and BSD, Google) and Firefox (MPL-2.0, Mozilla), linux x86_64.
# The tests also take a browser from the PATH, or from TACO_CHROMIUM and TACO_FIREFOX; this script is for a
# machine that has none. Nothing here uses node or npm.
#
#   scripts/fetch-browsers.sh [chromium] [firefox]
set -euo pipefail

dest="${TACO_BROWSERS:-$HOME/.cache/taco-browsers}"
want=("$@")
[ ${#want[@]} -gt 0 ] || want=(chromium firefox)
case "$(uname -s)-$(uname -m)" in
Linux-x86_64) ;;
*) echo "only linux x86_64 is handled here; install a browser and set TACO_CHROMIUM / TACO_FIREFOX" >&2; exit 2 ;;
esac
mkdir -p "$dest"

for b in "${want[@]}"; do
    case "$b" in
    chromium)
        [ -x "$dest/chromium/chrome-linux64/chrome" ] && { echo "chromium: have $dest/chromium"; continue; }
        version="$(curl -fsSL https://googlechromelabs.github.io/chrome-for-testing/LATEST_RELEASE_STABLE)"
        work="$(mktemp -d "$dest/dl.XXXXXX")"
        curl -fsSL -o "$work/chrome.zip" "https://storage.googleapis.com/chrome-for-testing-public/$version/linux64/chrome-linux64.zip"
        unzip -q "$work/chrome.zip" -d "$work/x"
        rm -rf "$dest/chromium"
        mkdir -p "$dest/chromium"
        mv "$work/x/chrome-linux64" "$dest/chromium/chrome-linux64"
        echo "$version" > "$dest/chromium/VERSION"
        rm -rf "$work"
        echo "chromium $version in $dest/chromium"
        ;;
    firefox)
        [ -x "$dest/firefox/firefox/firefox" ] && { echo "firefox: have $dest/firefox"; continue; }
        work="$(mktemp -d "$dest/dl.XXXXXX")"
        curl -fsSL -o "$work/firefox.tar.xz" "https://download.mozilla.org/?product=firefox-latest-ssl&os=linux64&lang=en-US"
        mkdir -p "$work/x"
        tar -xJf "$work/firefox.tar.xz" -C "$work/x"
        rm -rf "$dest/firefox"
        mkdir -p "$dest/firefox"
        mv "$work/x/firefox" "$dest/firefox/firefox"
        rm -rf "$work"
        echo "firefox in $dest/firefox"
        ;;
    *) echo "unknown browser $b" >&2; exit 2 ;;
    esac
done
