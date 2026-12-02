#!/usr/bin/env bash
# Fetches the manifest of the Taco Installer and checks it, so that `taco-feed build --installer` can write the
# `installer` block of the feed (docs/release.md, "The installer in the feed").
#
#   scripts/installer-block.sh <stable|preview> <out.json>
#
# Exit 0 with <out.json> written: the manifest passed every check.
# Exit 0 without the file: the manifest does not exist (404), so the feed gets no `installer` block, as before.
# Exit 1: the manifest exists and fails a check (checksum file, shape, URL, an archive's sha256 or size). The
# caller stops; a feed with a broken installer block is worse than none.
# INSTALLER_REPO overrides object-pl/taco-installer (for a test against a fork).
set -euo pipefail

channel="$1" out="$2"
repo="${INSTALLER_REPO:-object-pl/taco-installer}"
if [ "$channel" = stable ]; then
    base="https://github.com/$repo/releases/latest/download"
else
    base="https://github.com/$repo/releases/download/preview"
fi
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
name="installer-$channel.json"

fetch() { # url file: 0 when downloaded, 44 for a 404, exit 1 on another failure
    local code
    code="$(curl -sSL --retry 5 --retry-delay 5 --retry-all-errors -o "$2" -w '%{http_code}' "$1")" || return 1
    case "$code" in 200) return 0 ;; 404) return 44 ;; *) echo "error: $1 answered $code" >&2; return 1 ;; esac
}

status=0
fetch "$base/$name" "$work/$name" || status=$?
if [ "$status" = 44 ]; then
    echo "no installer manifest at $base/$name: the feed gets no installer block"
    exit 0
fi
[ "$status" = 0 ] || exit 1
fetch "$base/$name.sha256" "$work/$name.sha256" || { echo "error: $name has no $name.sha256" >&2; exit 1; }
(cd "$work" && sha256sum -c "$name.sha256") || { echo "error: $name does not match its checksum file" >&2; exit 1; }

# The shape the installer reads: a semver version and, per target, an https URL of the installer repository, a
# sha256 and a size.
jq -e --arg prefix "https://github.com/$repo/releases/" '
    (.version | type == "string" and test("^[0-9]+[.][0-9]+[.][0-9]+(-[0-9A-Za-z.-]+)?$"))
    and (.packages | type == "object" and length > 0)
    and (.packages | to_entries | all(
        (.key | test("^[a-z0-9_]+-[a-z0-9_]+-[a-z0-9_-]+$"))
        and (.value.url | type == "string" and startswith($prefix) and (endswith(".zip") or endswith(".tar.zst")))
        and (.value.sha256 | type == "string" and test("^[0-9a-f]{64}$"))
        and (.value.size | type == "number" and . > 0)))
' "$work/$name" >/dev/null || { echo "error: $name has the wrong shape" >&2; exit 1; }

# The archives are what the installer will download: check each against the manifest.
while read -r url sha size; do
    status=0
    fetch "$url" "$work/archive" || status=$?
    [ "$status" = 0 ] || { echo "error: cannot download $url" >&2; exit 1; }
    [ "$(sha256sum "$work/archive" | cut -d' ' -f1)" = "$sha" ] || { echo "error: sha256 of $url differs from the manifest" >&2; exit 1; }
    [ "$(stat -c %s "$work/archive")" = "$size" ] || { echo "error: size of $url differs from the manifest" >&2; exit 1; }
    echo "ok: $url"
done < <(jq -r '.packages[] | "\(.url) \(.sha256) \(.size)"' "$work/$name")

cp "$work/$name" "$out"
echo "installer $(jq -r .version "$out"): $(jq -r '.packages | keys | join(", ")' "$out")"
