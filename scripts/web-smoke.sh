#!/usr/bin/env bash
# The real check of alpha criterion 5 on one machine: a node with a fake project and rust-analyzer,
# the web bundle, and headless Firefox and Chrome that pair, open a file, type, wait for a
# diagnostic, save, and compare the file on the node (tests/web/smoke.mjs). Screenshots go to $SHOTS.
#
#   scripts/web-smoke.sh [firefox] [chromium]
#
# Needs what scripts/web-session.sh needs, and node with `npm install` done in tests/web. Headless
# Firefox has WebGL only with a display: set DISPLAY (an Xvfb is enough) or run under xvfb-run.
set -euo pipefail
cd "$(dirname "$0")/.."

work="${WORK:-$HOME/browser-taco/run}"
shots="${SHOTS:-$HOME/browser-taco/shots}"
browsers=("$@")
[ ${#browsers[@]} -gt 0 ] || browsers=(firefox chromium)
mkdir -p "$shots"

status=0
for b in "${browsers[@]}"; do
    scripts/web-session.sh start > /dev/null
    node tests/web/smoke.mjs --browser "$b" --url "http://${HOST:-127.0.0.1}:${PORT:-8099}/" \
        --code-file "$work/group/pair.code" --project "$work/project" --out "$shots" || status=1
done
scripts/web-session.sh stop
exit $status
