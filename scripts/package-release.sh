#!/usr/bin/env bash
# Packs the built binaries of one package into its release archive (docs/release.md).
#
#   scripts/package-release.sh <package> <target> <version> <release-dir> <out-dir> [<notices-file>]
#
# <package> is taco-editor, taco-node or taco-agent, <target> x86_64-pc-windows-msvc or x86_64-unknown-linux-gnu,
# <release-dir> the cargo `release` folder of that target. The archive is
# <out-dir>/<package>-<version>-<target>.zip (Windows) or .tar.zst (Linux), with the files at its
# top level: the binaries, LICENSE, THIRD-PARTY-NOTICES.txt and, except for taco-agent, licenses/ (fonts and icons).
# A program whose `--version` is not <version> stops the script, so it has to run on the system it was built for.
# taco-node holds taco-tray and taco-node on both systems; taco-editor for Linux also holds share/icons/hicolor.
set -euo pipefail

package="$1" target="$2" version="$3" release="$4" out="$5" notices="${6:-}"
repo="$(cd "$(dirname "$0")/.." && pwd)"

case "$target" in
    *windows*) ext=exe; archive=zip ;;
    *) ext=""; archive=tar.zst ;;
esac
bin() { echo "$1${ext:+.$ext}"; }
case "$package" in
    taco-editor) files=("$(bin taco)") ;;
    taco-node) files=("$(bin taco-tray)" "$(bin taco-node)") ;;
    taco-agent) files=("$(bin taco-agent)") ;;
    *) echo "unknown package $package" >&2; exit 2 ;;
esac

stage="$(mktemp -d)"
answer="$(mktemp)"
trap 'rm -rf "$stage" "$answer"' EXIT
for f in "${files[@]}"; do
    # Each program has to say the version of the release. The time limit is for a program without `--version`, which
    # would start instead (taco-tray runs the node).
    # Into a file and not a pipe: a child that outlives the time limit would keep a pipe open.
    timeout 30 "$release/$f" --version </dev/null >"$answer" || echo "(and failed)" >>"$answer"
    said="$(tr -d '\r' <"$answer")"
    if [ "$said" != "${f%.exe} $version" ]; then
        echo "$f says '$said', the release is $version" >&2
        exit 1
    fi
    cp "$release/$f" "$stage/$f"
done
cp "$repo/LICENSE" "$stage/LICENSE"
[ -n "$notices" ] && cp "$notices" "$stage/THIRD-PARTY-NOTICES.txt"
# The agent has no fonts or icons; its dependencies are in THIRD-PARTY-NOTICES.txt.
if [ "$package" != taco-agent ]; then
    mkdir "$stage/licenses"
    cp "$repo"/assets/fonts/LICENSE-*.txt "$stage/licenses/"
fi
# The editor for Linux also carries its icons for the icon theme (assets/icons/hicolor, made from the Rustaco mark
# with `make-icon` of taco-installer); the installer copies them to ~/.local/share/icons and names the first one in
# the launcher. Windows has the icon inside the .exe.
if [ "$package" = taco-editor ] && [ -z "$ext" ]; then
    mkdir -p "$stage/share/icons"
    cp -r "$repo/assets/icons/hicolor" "$stage/share/icons/hicolor"
fi

mkdir -p "$out"
out="$(cd "$out" && pwd)"
name="$package-$version-$target.$archive"
rm -f "$out/$name"
if [ "$archive" = zip ]; then
    (cd "$stage" && 7z a -tzip -bso0 "$out/$name" .)
else
    tar -C "$stage" -I 'zstd -19 -T0' -cf "$out/$name" .
fi
echo "$out/$name"
