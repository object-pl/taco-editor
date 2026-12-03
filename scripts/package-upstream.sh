#!/usr/bin/env bash
# Packs a package that Taco does not build into its release archive (docs/release.md, "Upstream packages").
#
#   scripts/package-upstream.sh <package> <target> <out-dir>
#
# <package> is rust-analyzer, node-runtime, agent-claude-code or agent-kilo; <target> is
# x86_64-pc-windows-msvc or x86_64-unknown-linux-gnu. release/upstream.json pins the version and, for the
# downloads, the sha256 of the upstream file. The npm agents are installed with `npm ci --ignore-scripts` from
# the lockfile in release/agents/<name>, on the OS of the target (the platform binaries are optional packages).
# The archive is <out-dir>/<package>-<pinned version>-<target>.zip or .tar.zst, files at its top level.
set -euo pipefail

package="$1" target="$2" out="$3"
repo="$(cd "$(dirname "$0")/.." && pwd)"
pins="$repo/release/upstream.json"

pin() { PINS="$pins" node -p "const p=JSON.parse(require('fs').readFileSync(process.env.PINS,'utf8'))[process.argv[1]]; const v=(${2}); v===undefined?'':v" "$package"; }
[ -n "$(pin x 'p&&p.kind')" ] || { echo "$package is not in release/upstream.json" >&2; exit 2; }

case "$target" in
    *windows*) exe=".exe"; archive=zip ;;
    *) exe=""; archive=tar.zst ;;
esac
version="$(pin x p.version)"
kind="$(pin x p.kind)"

work="$(mktemp -d)"
stage="$(mktemp -d)"
trap 'rm -rf "$work" "$stage"' EXIT

# Downloads the pinned file of the target into $work/download and checks its sha256.
fetch() {
    local url sha
    url="$(pin x "p.targets['$target'].url")"
    sha="$(pin x "p.targets['$target'].sha256")"
    [ -n "$url" ] || { echo "$package has no pin for $target" >&2; exit 2; }
    curl -fsSL --retry 3 -o "$work/download" "$url"
    echo "$sha  $work/download" | sha256sum -c - >/dev/null || { echo "sha256 of $url differs from the pin" >&2; exit 1; }
    download_url="$url"
    download_sha="$sha"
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
        cp "$repo/$(pin x p.licenses)"/* "$stage/licenses/"
        ;;
    node)
        fetch
        # The checksum of the official SHASUMS256.txt must agree with the pin.
        curl -fsSL --retry 3 -o "$work/SHASUMS256.txt" "$(pin x p.shasums)"
        file="${download_url##*/}"
        grep -q "^$download_sha  $file\$" "$work/SHASUMS256.txt" || { echo "SHASUMS256.txt does not list the pinned sha256 for $file" >&2; exit 1; }
        mkdir "$work/x"
        if [ "$archive" = zip ]; then
            unzip_to "$work/download" "$work/x"
        else
            tar -C "$work/x" -xJf "$work/download"
        fi
        root="$(echo "$work"/x/node-v*)"
        if [ "$archive" = zip ]; then cp "$root/node.exe" "$stage/node.exe"; else cp "$root/bin/node" "$stage/node"; chmod 755 "$stage/node"; fi
        cp "$root/LICENSE" "$stage/LICENSE"
        mkdir "$stage/licenses"
        printf 'node %s MIT, the text with the licences of its bundled components is ../LICENSE (from the official archive %s)\n' \
            "$version" "$file" > "$stage/licenses/INDEX.txt"
        ;;
    npm)
        case "$(uname -s)-$archive" in
            MINGW*-zip|MSYS*-zip|CYGWIN*-zip|Linux-tar.zst) ;;
            *) echo "$package for $target has to be built on that OS (npm installs the platform packages of the host)" >&2; exit 2 ;;
        esac
        src="$repo/$(pin x p.dir)"
        cp "$src/package.json" "$src/package-lock.json" "$stage/"
        (cd "$stage" && npm ci --ignore-scripts --omit=dev --no-audit --no-fund --loglevel=error)
        # The installer refuses links in an archive, and the shims in .bin are links (Linux) or cmd files that
        # point outside the package (Windows). The entry script is started by name.
        rm -rf "$stage/node_modules/.bin" "$stage/node_modules/.package-lock.json"
        if [ -n "$(find "$stage" -type l)" ]; then
            echo "links remain in the installed tree:" >&2; find "$stage" -type l >&2; exit 1
        fi
        [ -f "$stage/$(pin x p.entry)" ] || { echo "entry script $(pin x p.entry) is missing" >&2; exit 1; }
        have="$(node -p "require(process.argv[1]).version" "$stage/node_modules/$(pin x p.npm)/package.json")"
        [ "$have" = "$version" ] || { echo "installed $have, pinned $version" >&2; exit 1; }
        node "$repo/scripts/collect-licenses.mjs" "$stage"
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
