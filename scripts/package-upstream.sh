#!/usr/bin/env bash
# Packs a package that Taco does not build into its release archive (docs/release.md, "Upstream packages").
#
#   scripts/package-upstream.sh <package> <target> <out-dir>
#
# <package> is rust-analyzer; <target> is x86_64-pc-windows-msvc or x86_64-unknown-linux-gnu.
# release/upstream.json pins the version and the sha256 of the upstream file; the pins are read with jq.
# The archive is <out-dir>/<package>-<pinned version>-<target>.zip or .tar.zst, files at its top level.
set -euo pipefail

package="$1" target="$2" out="$3"
repo="$(cd "$(dirname "$0")/.." && pwd)"
pins="$repo/release/upstream.json"

# pin <jq path below the package>: `pin .version`, `pin ".targets[\"$target\"].url"`. Empty when absent.
pin() { jq -r --arg package "$package" ".[\$package]${1} // empty" "$pins"; }
[ -n "$(pin .kind)" ] || { echo "$package is not in release/upstream.json" >&2; exit 2; }

case "$target" in
    *windows*) archive=zip ;;
    *) archive=tar.zst ;;
esac
version="$(pin .version)"
kind="$(pin .kind)"

work="$(mktemp -d)"
stage="$(mktemp -d)"
trap 'rm -rf "$work" "$stage"' EXIT

# Downloads the pinned file of the target into $work/download and checks its sha256.
fetch() {
    local url sha
    url="$(pin ".targets[\"$target\"].url")"
    sha="$(pin ".targets[\"$target\"].sha256")"
    [ -n "$url" ] || { echo "$package has no pin for $target" >&2; exit 2; }
    curl -fsSL --retry 3 -o "$work/download" "$url"
    echo "$sha  $work/download" | sha256sum -c - >/dev/null || { echo "sha256 of $url differs from the pin" >&2; exit 1; }
}

unzip_to() {
    if command -v unzip >/dev/null; then unzip -q "$1" -d "$2"; else 7z x -bso0 -o"$2" "$1"; fi
}

case "$kind" in
    binary)
        fetch
        if [ "$archive" = zip ]; then
            unzip_to "$work/download" "$work/x"
            cp "$work/x/rust-analyzer.exe" "$stage/rust-analyzer.exe"
        else
            gunzip -c "$work/download" > "$stage/rust-analyzer"
            chmod 755 "$stage/rust-analyzer"
        fi
        mkdir "$stage/licenses"
        cp "$repo/$(pin .licenses)"/* "$stage/licenses/"
        ;;
    *) echo "unknown kind $kind" >&2; exit 2 ;;
esac

mkdir -p "$out"
out="$(cd "$out" && pwd)"
name="$package-$version-$target.$archive"
rm -f "$out/$name"
if [ "$archive" = zip ]; then
    if command -v 7z >/dev/null; then (cd "$stage" && 7z a -tzip -bso0 "$out/$name" .); else (cd "$stage" && zip -qr "$out/$name" .); fi
else
    tar -C "$stage" -I 'zstd -19 -T0' -cf "$out/$name" .
fi
echo "$out/$name"
