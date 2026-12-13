#!/usr/bin/env bash
# Starts what a browser needs on this machine: a relay of its own, a node that hosts a small fake
# Rust project as a session, and the web bundle on a port. For the real check of the browser
# criterion (docs/testing.md) and for trying the web build by hand.
#
#   scripts/web-session.sh start    # builds nothing; needs web/dist, taco-node and iroh-relay
#   scripts/web-session.sh stop
#
# Environment: WORK (default ~/browser-taco/run), HOST (the address the page reaches this machine at,
# default 127.0.0.1; use the LAN address for a tablet), PORT (default 8099), RELAY_PORT (default 3340),
# TACO_NODE (the taco-node binary, default target/debug/taco-node of CARGO_TARGET_DIR), IROH_RELAY
# (default iroh-relay on PATH), DIST (default web/dist). The pairing code is written to
# $WORK/group/pair.code, a new one after each browser that joined.
set -euo pipefail
cd "$(dirname "$0")/.."

work="${WORK:-$HOME/browser-taco/run}"
host="${HOST:-127.0.0.1}"
port="${PORT:-8099}"
relay_port="${RELAY_PORT:-3340}"
node_bin="${TACO_NODE:-${CARGO_TARGET_DIR:-target}/debug/taco-node}"
relay_bin="${IROH_RELAY:-iroh-relay}"
dist="${DIST:-web/dist}"

stop() {
    for f in node relay; do
        if [ -f "$work/$f.pid" ]; then
            kill "$(cat "$work/$f.pid")" 2>/dev/null || true
            rm -f "$work/$f.pid"
        fi
    done
}

case "${1:-start}" in
stop)
    stop
    ;;
start)
    stop
    rm -rf "$work"
    mkdir -p "$work/group" "$work/project/src"
    cat > "$work/project/Cargo.toml" <<'TOML'
[package]
name = "demo"
version = "0.1.0"
edition = "2021"

[dependencies]
TOML
    printf 'fn main() {\n    println!("hello");\n}\n' > "$work/project/src/main.rs"

    # A relay without TLS, on plain HTTP: the page opens a WebSocket to it. For a machine that is not
    # this one, the bind address is the LAN address.
    cat > "$work/relay.toml" <<TOML
enable_relay = true
http_bind_addr = "0.0.0.0:$relay_port"
enable_quic_addr_discovery = false
enable_metrics = false
TOML
    "$relay_bin" --dev --config-path "$work/relay.toml" > "$work/relay.log" 2>&1 &
    echo $! > "$work/relay.pid"

    "$node_bin" init --group-dir "$work/group" --name web-node --recovery-code-file "$work/group.code" > "$work/init.log" 2>&1
    # The language server the node starts must not build into this workspace's target directory.
    env -u CARGO_TARGET_DIR -u CARGO_JOBS -u RUSTFLAGS "$node_bin" run --group-dir "$work/group" --name web-node --relay "http://$host:$relay_port" \
        --web-workspace "demo=$work/project" --web-listen "0.0.0.0:$port" --web-assets "$dist" \
        --web-pair-secs 86400 > "$work/node.log" 2>&1 &
    echo $! > "$work/node.pid"
    for _ in $(seq 1 60); do
        [ -s "$work/group/pair.code" ] && break
        sleep 0.5
    done
    if [ ! -s "$work/group/pair.code" ]; then
        echo "the node wrote no pairing code; see $work/node.log" >&2
        tail -20 "$work/node.log" >&2
        exit 1
    fi
    echo "page:  http://$host:$port/"
    echo "relay: http://$host:$relay_port/"
    echo "code:  $work/group/pair.code"
    ;;
*)
    echo "usage: $0 start|stop" >&2
    exit 2
    ;;
esac
