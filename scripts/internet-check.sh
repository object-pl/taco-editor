#!/usr/bin/env bash
# The check of Taco over the real internet (docs/internet-check/README.md): a headless node on a
# machine on another network (a VPS), another node on this machine, and the git remote that is the meeting
# point of the group. Meant for the Linux laptop, which has the tablet on adb, a browser and ssh to the VPS.
#
#   scripts/internet-check.sh install       copy taco-node to the VPS, make the group, push the demo crate
#   scripts/internet-check.sh tasks [auto|relay]
#                                           `cargo test` announced here, pinned to the node on the VPS
#   scripts/internet-check.sh handover      a session written here is opened by the node on the VPS
#   scripts/internet-check.sh browser       the web build in headless Chromium here, a node on the VPS
#   scripts/internet-check.sh tablet-handover  a session handover between this machine and the tablet, both ways
#   scripts/internet-check.sh tablet        `cargo test` started in the Taco app on the tablet runs on the node on the VPS (not in `all`;
#                                           TABLET_TUNNEL=1 uses a git server here reached through ssh -R and adb reverse)
#                                           (TABLET_RELAY_SETTING=1 gives the tablet the relay as network.relay in machine.toml, not as the file `relay`)
#   scripts/internet-check.sh peers-ref     what the git host holds in refs/taco/<group>/peers
#   scripts/internet-check.sh all           the four checks above, then `stop`
#   scripts/internet-check.sh stop          stop the node on the VPS (nothing else is left running)
#   scripts/internet-check.sh clean         remove everything of the check from the VPS
#
# Every check prints lines `key=value` on stdout (what tests/features/internet.feature reads) and the
# log of what happened on stderr; the raw output of each run is kept in $WORK/ev.
#
# Environment (nothing has a default that names a real machine or account):
#   VPS_SSH          how to reach the VPS as a user that may `sudo -u $VPS_USER`, e.g. root@host (or in scripts/devices.local.env)
#   GIT_REMOTE       https URL of the private test repository (the meeting point and the snapshot remote)
#   TACO_SESSION_TOKEN  the token for GIT_REMOTE (never printed; written to a 0600 file on the VPS)
#   VPS_USER         the unprivileged user the VPS node runs as (default taco-test; must exist)
#   VPS_NODE         the taco-node binary built for the VPS (a Linux binary of an old enough glibc)
#   TACO_NODE        the taco-node binary of this machine (default target/debug/taco-node)
#   WORK             where the check keeps its files (default ~/work/internet-check)
#   RELAY            relay choice for both nodes: public (default), none or a URL (docs/security.md)
#   SKIP_BROWSER     set to leave the browser out of `all`
# The VPS needs a Rust toolchain for the user (rustup; with `build.target = x86_64-unknown-linux-musl`
# and `rust-lld` in ~/.cargo/config.toml when there is no C compiler), as `install` prints. Fake data only.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
. "$repo/scripts/lib/devices.sh"
devices_require VPS_SSH || exit 1
vps_ssh="$VPS_SSH"
remote="${GIT_REMOTE:?GIT_REMOTE is not set}"
: "${TACO_SESSION_TOKEN:?TACO_SESSION_TOKEN is not set}"
vps_user="${VPS_USER:-taco-test}"
vps_home="/home/$vps_user"
vps_dir="$vps_home/internet-test"
node="${TACO_NODE:-${CARGO_TARGET_DIR:-$repo/target}/debug/taco-node}"
work="${WORK:-$HOME/work/internet-check}"
relay="${RELAY:-public}"
ev="$work/ev"
mkdir -p "$ev"
export TACO_SESSION_TOKEN

say() { echo "$*" >&2; }
out() { echo "$1=$2"; }
vps() { ssh -o BatchMode=yes -o ConnectTimeout=10 "$vps_ssh" "$@"; }
vps_as() { vps "sudo -u $vps_user -H bash -lc $(printf '%q' "$*")"; }
now() { date +%s.%N; }
since() { echo "$(now) - $1" | bc; }
auth() { printf 'taco:%s' "$TACO_SESSION_TOKEN" | base64 -w0; }
git_remote() { git -c "http.extraHeader=Authorization: Basic $(auth)" "$@"; }

# --- the VPS node -------------------------------------------------------------------------------

install_helpers() {
    vps "cat > $vps_dir/start-node.sh && chmod 755 $vps_dir/start-node.sh && chown $vps_user: $vps_dir/start-node.sh" <<EOF
#!/bin/bash
# Starts the Taco test node of the internet check (own files only). EXTRA adds options to \`run\`.
cd "\$(dirname "\$0")"
export PATH=\$HOME/.cargo/bin:\$PATH
export TACO_SESSION_TOKEN="\$(cat token)"
[ -f node.pid ] && kill -0 "\$(cat node.pid)" 2>/dev/null && { echo "already running: \$(cat node.pid)"; exit 0; }
setsid nohup bin/taco-node run --group-dir group --name vps --form-factor server --relay "\${RELAY:-public}" \${EXTRA:-} \\
  --peers-remote "$remote" > node.log 2>&1 < /dev/null &
echo \$! > node.pid
echo "started \$(cat node.pid)"
EOF
    vps "cat > $vps_dir/stop-node.sh && chmod 755 $vps_dir/stop-node.sh && chown $vps_user: $vps_dir/stop-node.sh" <<'EOF'
#!/bin/bash
cd "$(dirname "$0")"
[ -f node.pid ] && kill "$(cat node.pid)" 2>/dev/null && echo "stopped $(cat node.pid)"
rm -f node.pid
EOF
}

start_vps_node() { # extra options
    vps_as "$vps_dir/stop-node.sh" >/dev/null
    vps_as "RELAY='$relay' EXTRA='$*' $vps_dir/start-node.sh" >&2
    for _ in $(seq 1 30); do
        vps_as "grep -q 'peer list: published' $vps_dir/node.log" 2>/dev/null && return 0
        sleep 1
    done
    say "FAIL: the node on the VPS did not publish its address"
    return 1
}

# --- install ------------------------------------------------------------------------------------

make_demo_project() { # dir
    mkdir -p "$1/src"
    printf '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n' > "$1/Cargo.toml"
    printf 'target\n' > "$1/.gitignore"
    cat > "$1/src/lib.rs" <<'EOF'
pub fn add(a: u32, b: u32) -> u32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(2, 2), 4);
    }

    #[test]
    fn prints_for_three_seconds() {
        for i in 1..=3 {
            println!("tick {i} of 3");
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        assert_eq!(add(40, 2), 42);
    }
}
EOF
}

do_install() {
    : "${VPS_NODE:?VPS_NODE is not set}"
    say "== the VPS"
    vps "test -d $vps_home" || { say "FAIL: no user $vps_user on the VPS"; return 1; }
    vps_as 'command -v cargo >/dev/null || ls ~/.cargo/bin/cargo' >/dev/null 2>&1 \
        || say "note: no Rust toolchain for $vps_user on the VPS: install rustup and, without a C compiler, the musl target (see the header)"
    vps "mkdir -p $vps_dir/bin && chown -R $vps_user: $vps_dir"
    scp -q "$VPS_NODE" "$vps_ssh:$vps_dir/bin/taco-node" && vps "chown $vps_user: $vps_dir/bin/taco-node; chmod 755 $vps_dir/bin/taco-node"
    printf '%s' "$TACO_SESSION_TOKEN" | vps "cat > $vps_dir/token && chown $vps_user: $vps_dir/token && chmod 600 $vps_dir/token"
    install_helpers
    say "== the group"
    rm -rf "$work/gm" "$work/gtablet" "$work/proj"
    "$node" init --group-dir "$work/gm" --name mz1 > /dev/null || return 1
    vpsid="$(vps_as "rm -rf $vps_dir/group; $vps_dir/bin/taco-node device --group-dir $vps_dir/group" | awk '{print $NF}')"
    "$node" enroll --group-dir "$work/gm" --device "$vpsid" --name vps > /dev/null || return 1
    # The tablet is the third device: its identity is made here and pushed by `tablet` (the app has no CLI).
    tabid="$("$node" device --group-dir "$work/gtablet" | awk '{print $NF}')"
    "$node" enroll --group-dir "$work/gm" --device "$tabid" --name tablet > /dev/null || return 1
    cp "$work/gm/group.state" "$work/gtablet/group.state"
    scp -q "$work/gm/group.state" "$vps_ssh:$vps_dir/group/group.state" && vps "chown $vps_user: $vps_dir/group/group.state"
    say "== the demo crate"
    make_demo_project "$work/proj"
    g() { git -C "$work/proj" -c user.name="Taco Test" -c user.email=taco@example.invalid "$@"; }
    g init -q -b main && g add . && g commit -q -m "demo crate (fake data)"
    git_remote -C "$work/proj" push -q "$remote" main || { say "FAIL: push of the demo crate"; return 1; }
    out installed yes
}

# --- tasks --------------------------------------------------------------------------------------

do_tasks() { # auto | relay
    local mode="${1:-auto}" paths=() label
    label="tasks-$mode"
    [ "$mode" = relay ] && paths=(--paths relay)
    start_vps_node || return 1
    local head file="$ev/$label.txt" t0
    head="$(git -C "$work/proj" rev-parse HEAD)"
    t0="$(now)"
    # Every line of the output is stamped with the time it arrived here, to show that it streams.
    timeout 240 "$node" run --group-dir "$work/gm" --name mz1 --form-factor laptop --relay "$relay" "${paths[@]}" \
        --peers-remote "$remote" --repo "$work/proj" --project demo --kind test --expect 2 --pin vps \
        --snapshot "$head" --remote "$remote" --announce "cargo test -- --nocapture" --exit-when-done 2>&1 \
        | while IFS= read -r line; do printf '%s %s\n' "$(date +%s.%N)" "$line"; done > "$file"
    local code=${PIPESTATUS[0]} secs
    secs="$(since "$t0")"
    local ran path first last
    ran="$(grep -oE 'ran on [a-z0-9-]+: exit code -?[0-9]+ in [0-9]+ ms' "$file" | tail -1)"
    path="$(grep -E ' path (to|from) ' "$file" | tail -1 | sed -E 's/.* path (to|from) [0-9a-f]+: (relay|direct).*/\2/')"
    first="$(grep -m1 'tick 1 of 3' "$file" | cut -d' ' -f1)"
    last="$(grep 'tick 3 of 3' "$file" | tail -1 | cut -d' ' -f1)"
    out mode "$mode"
    out exit "$code"
    out ran_on "$(echo "$ran" | sed -E 's/ran on ([a-z0-9-]+):.*/\1/')"
    out task_exit "$(echo "$ran" | sed -E 's/.*exit code (-?[0-9]+) in.*/\1/')"
    out task_ms "$(echo "$ran" | sed -E 's/.* in ([0-9]+) ms/\1/')"
    out seconds "$secs"
    out final_path "${path:-unknown}"
    out ticks_received "$(grep -c 'tick [123] of 3' "$file")"
    out tick_spread_seconds "$([ -n "$first" ] && [ -n "$last" ] && echo "$last - $first" | bc || echo unknown)"
    out streamed_output "$([ -n "$first" ] && [ -n "$last" ] && [ "$(echo "$last - $first > 1.5" | bc)" = 1 ] && echo yes || echo no)"
}

# --- handover -----------------------------------------------------------------------------------

do_handover() {
    # Node A here has a session open on a checkout, a file changes, A is stopped (its close takes the last
    # snapshot and releases the lease); node B on the VPS opens the session on its own checkout.
    # Both go through the git remote; the iroh paths are not involved (sessions are git, docs/security.md).
    local a="$work/ho-a" log_a="$ev/handover-a.txt" t0 restore_s
    rm -rf "$a" "$work/ho-gdir"
    # A clean start: the session refs of an earlier run (a lease that was never released) go; the peer list stays.
    git_remote ls-remote "$remote" 2>/dev/null | awk '/refs\/taco\// && !/\/peers$/ {print $2}' \
        | while read -r ref; do git_remote -C "$work/proj" push -q "$remote" ":$ref" >&2 || true; done
    git_remote clone -q "$remote" "$a" 2>/dev/null || { say "FAIL: clone"; return 1; }
    git -C "$a" checkout -q main
    mkdir -p "$work/ho-gdir"
    # Both sessions use the group of the check (the same device on both sides would hold the lease twice, so A
    # is this machine's device and B is the VPS node's device).
    cp "$work/gm/device.key" "$work/gm/group.key" "$work/gm/group.state" "$work/ho-gdir/"
    "$node" run --group-dir "$work/ho-gdir" --name mz1-session --form-factor laptop --relay "$relay" \
        --repo "$a" --session-remote "$remote" > "$log_a" 2>&1 &
    local pa=$!
    for _ in $(seq 1 30); do grep -q 'session: open' "$log_a" && break; sleep 1; done
    out session_open_here "$(grep -q 'session: open' "$log_a" && echo yes || echo no)"
    local marker="handover marker $(date +%s)"
    printf '%s\n' "$marker" > "$a/handover.txt"
    sleep 3
    t0="$(now)"
    kill -INT "$pa" 2>/dev/null
    wait "$pa" 2>/dev/null
    out lease_released "$(grep -q 'lease released' "$log_a" && echo yes || echo no)"
    # B: a checkout on the VPS opens the session.
    vps_as "rm -rf $vps_dir/ho-b $vps_dir/ho-gdir; mkdir -p $vps_dir/ho-gdir; cp $vps_dir/group/device.key $vps_dir/group/group.state $vps_dir/ho-gdir/; git -c 'http.extraHeader=Authorization: Basic $(auth)' clone -q '$remote' $vps_dir/ho-b && git -C $vps_dir/ho-b checkout -q main" >&2
    cat > "$work/ho-b.sh" <<EOS
cd $vps_dir || exit 1
export TACO_SESSION_TOKEN=\$(cat token)
start=\$(date +%s.%N)
timeout 60 bin/taco-node run --group-dir ho-gdir --name vps-session --form-factor server --relay '$relay' --repo $vps_dir/ho-b --session-remote '$remote' > ho-b.log 2>&1 &
pid=\$!
for i in \$(seq 1 50); do grep -qE 'session: (open|held)|session: cannot|unreachable' ho-b.log 2>/dev/null && break; sleep 0.5; done
echo "RESTORE_SECONDS \$(echo "\$(date +%s.%N) - \$start" | bc)"
sleep 1
kill -INT \$pid; wait \$pid 2>/dev/null
cat ho-b.log
sed 's/^/FILE: /' ho-b/handover.txt 2>/dev/null
EOS
    ssh -o BatchMode=yes "$vps_ssh" "cat > $vps_dir/ho-b.sh && chown $vps_user: $vps_dir/ho-b.sh" < "$work/ho-b.sh"
    vps_as "bash $vps_dir/ho-b.sh" > "$ev/handover-b.txt" 2>&1
    restore_s="$(awk '/^RESTORE_SECONDS/ {print $2}' "$ev/handover-b.txt")"
    out opened_on_vps "$(grep -q 'session: open, 1 file' "$ev/handover-b.txt" && echo yes || echo no)"
    out file_restored "$(grep -qxF "FILE: $marker" "$ev/handover-b.txt" && echo yes || echo no)"
    out seconds_from_release_to_restore "$(since "$t0")"
    out seconds_node_start_to_open "${restore_s:-unknown}"
}

# --- browser ------------------------------------------------------------------------------------

do_browser() {
    local dist="${WEB_DIST:-$repo/web/dist}" port=8099 http_pid t0
    [ -f "$dist/index.html" ] || { say "FAIL: no web bundle in $dist (scripts/build-web.sh, or the taco-web artifact of CI)"; return 1; }
    vps_as "mkdir -p $vps_dir/webproject/src; cd $vps_dir/webproject; [ -f Cargo.toml ] || printf '[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n' > Cargo.toml; printf 'fn main() {\n    println!(\"hello\");\n}\n' > src/main.rs" >&2
    start_vps_node --web-workspace "demo=$vps_dir/webproject" --web-pair-secs 1800 || return 1
    vps_as "cat $vps_dir/group/pair.code" > "$ev/pair.code"
    python3 -m http.server "$port" --bind 127.0.0.1 --directory "$dist" > "$ev/http.log" 2>&1 &
    http_pid=$!
    sleep 1
    (cd "$repo" && cargo build -q -p taco-web-driver --bin taco-web-smoke >&2)
    t0="$(now)"
    mkdir -p "$ev/shots"
    (cd "$repo" && timeout 280 cargo run -q -p taco-web-driver --bin taco-web-smoke -- --browser chromium --url "http://127.0.0.1:$port/" \
        --code-file "$ev/pair.code" --project "$vps_dir/webproject" --project-ssh "$vps_ssh" --out "$ev/shots") > "$ev/browser.txt" 2>&1
    local code=$?
    kill "$http_pid" 2>/dev/null
    out browser_exit "$code"
    out browser_seconds "$(since "$t0")"
    out browser_saved "$(grep -q 'saved: the file on the node has the typed text' "$ev/browser.txt" && echo yes || echo no)"
    out browser_problems "$(sed -nE 's/.*rust-analyzer reported ([0-9]+) problem.*/\1/p' "$ev/browser.txt" | tail -1)"
    vps_as "$vps_dir/stop-node.sh" >/dev/null
}

# --- the tablet ---------------------------------------------------------------------------------
# The Taco app of a preview build (release signed) on the Galaxy Tab on adb, driven through the accessibility tree
# (scripts/tablet-ui.py). `install` made the tablet's identity ($work/gtablet). Every adb call takes `flock ~/tablet.lock`;
# only the package pl.taco.editor is touched.
#
# Two ways to give the tablet and the VPS the same session remote:
#   default            the https remote of the check, with the token in a file on the tablet (`session.token_file`, needs a
#                      preview build from 2026-12-03 or later);
#   TABLET_TUNNEL=1    a git server on 127.0.0.1 of this machine, reached by the tablet through `adb reverse` and by the VPS
#                      through `ssh -R`, so that every machine fetches from http://127.0.0.1:PORT/ (the only plain http the
#                      session code accepts). It needs no token, so it works with any build.
# How the tablet and the VPS find each other: by default each gets the other's relay in `peers.txt`. TABLET_PEERS=list leaves
# `peers.txt` out and relies on the peer list on the remote, which needs an app whose node reads it without a `git` binary
# (the build of 2026-12-03 has the list only on machines with git: "peer list: session store unavailable: cannot run git").

pkg=pl.taco.editor
tfiles="/sdcard/Android/data/$pkg/files"
tcfg="$tfiles/cfg"
tport="${TABLET_PORT:-9431}"
tpids=()
tadb() { flock -w 300 "$HOME/tablet.lock" adb "$@"; }
tui() { TABLET_LOCK="$HOME/tablet.lock" python3 "$repo/scripts/tablet-ui.py" "$@"; }
tshot() { tadb exec-out screencap -p > "$ev/$1.png"; }

tablet_cleanup() {
    for p in "${tpids[@]}"; do kill "$p" 2>/dev/null; done
    tpids=()
    [ -n "${TABLET_TUNNEL:-}" ] && tadb reverse --remove "tcp:$tport" >/dev/null 2>&1
    tadb shell am force-stop "$pkg" >/dev/null 2>&1
    tadb shell "rm -f $tcfg/token" >/dev/null 2>&1
}

tablet_tunnel() { # serves a bare repository here and makes 127.0.0.1:$tport reach it from the VPS and the tablet
    local dir="$work/tunnel"
    rm -rf "$dir"; mkdir -p "$dir/remote"
    git clone -q --bare "$work/proj" "$dir/remote/repo.git" && git -C "$dir/remote/repo.git" config http.receivepack true
    TACO_PORT="$tport" python3 "$repo/crates/taco-session/tests/support/http_backend.py" "$dir/remote" > "$dir/port.txt" 2> "$dir/http.err" &
    tpids+=($!)
    sleep 2
    ssh -o BatchMode=yes -o ExitOnForwardFailure=yes -N -R "$tport:127.0.0.1:$tport" "$vps_ssh" &
    tpids+=($!)
    tadb reverse "tcp:$tport" "tcp:$tport" > /dev/null || return 1
    for _ in $(seq 1 15); do
        vps "curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:$tport/repo.git/info/refs?service=git-upload-pack" 2>/dev/null | grep -q 200 && return 0
        sleep 1
    done
    say "FAIL: the git server is not reachable from the VPS through the tunnel"
    return 1
}

tablet_start() { # puts the project and the configuration on the tablet and starts the app; tablet_remote is set
    local t="$work/tcfg" line
    line="$(vps_as "awk '{print \$1, \$2}' $vps_dir/group/self.addr")"
    rm -rf "$t"; mkdir -p "$t/identity" "$t/node"
    cp "$work/gtablet/device.key" "$work/gtablet/group.state" "$t/identity/"
    cp "$work/gtablet/device.key" "$work/gtablet/group.state" "$t/node/"
    [ "${TABLET_PEERS:-file}" = file ] && echo "$line" > "$t/node/peers.txt"
    # TABLET_RELAY_SETTING=1 gives the relay as `network.relay` in machine.toml instead of the file `relay`.
    if [ -z "${TABLET_RELAY_SETTING:-}" ]; then
        case "$relay" in public) : > "$t/node/relay" ;; none) ;; *) echo "$relay" > "$t/node/relay" ;; esac
    fi
    if [ -n "${TABLET_TUNNEL:-}" ]; then
        tablet_remote="http://127.0.0.1:$tport/repo.git"
        printf '[lsp]\nrust = "off"\n[session]\nremote = "%s"\n' "$tablet_remote" > "$t/machine.toml"
    else
        tablet_remote="$remote"
        printf '[lsp]\nrust = "off"\n[session]\nremote = "%s"\ntoken_file = "%s/token"\n' "$remote" "$tcfg" > "$t/machine.toml"
        (umask 077; printf '%s' "$TACO_SESSION_TOKEN" > "$t/token")
    fi
    [ -n "${TABLET_RELAY_SETTING:-}" ] && printf '[network]\nrelay = "%s"\n' "$relay" >> "$t/machine.toml"
    tadb shell am force-stop "$pkg"
    tadb shell "rm -rf $tfiles/workspace $tcfg; mkdir -p $tfiles/workspace $tcfg"
    tadb push "$work/proj/." "$tfiles/workspace/" > /dev/null
    tadb push "$t/." "$tcfg/" > /dev/null
    tadb shell "chmod -R a+rwX $tfiles/workspace $tcfg" 2>/dev/null
    rm -f "$t/token"
    tadb shell am start -S -n "$pkg/.MainActivity" --es config "$tcfg" > /dev/null
    tui wait Explorer 40 || { say "FAIL: the app did not come up"; return 1; }
    sleep 4
    if [ "${TABLET_PEERS:-file}" = file ]; then
        # The VPS gets the tablet's relay from the tablet's address file (peers.txt wins over the list).
        local self
        self="$(tadb exec-out cat "$tcfg/node/self.addr" 2>/dev/null | tr -d '\r' | head -1 | awk '{print $1, $2}')"
        [ -n "$self" ] || { say "FAIL: the node of the app wrote no address"; return 1; }
        printf '%s\n' "$self" | vps "cat > $vps_dir/group/peers.txt && chown $vps_user: $vps_dir/group/peers.txt"
        sleep 3
    fi
}

tablet_pull_log() { # label: the node log of the app, addresses replaced
    tadb exec-out cat "$tcfg/node/node.log" 2>/dev/null \
        | sed -E 's/\b([0-9]{1,3}\.){3}[0-9]{1,3}\b/192.0.2.1/g' > "$ev/$1-node.log"
}

do_tablet() {
    local tablet_remote
    trap tablet_cleanup RETURN
    [ "${TABLET_PEERS:-file}" = list ] && vps_as "rm -f $vps_dir/group/peers.txt"   # only the peer list on the remote tells the VPS where the tablet is
    start_vps_node || return 1
    [ -n "${TABLET_TUNNEL:-}" ] && { tablet_tunnel || return 1; }
    tablet_start || return 1
    tui text 'Session' > "$ev/tablet-session-status.txt"
    # A dialog ("the session remote cannot be reached") would take the key; the editor must have the focus.
    tui has 'cannot be reached' && tui tap Close >/dev/null 2>&1
    local try
    for try in 1 2 3; do
        # Key events reach the app after a touch on a menu; Escape closes the menu again.
        tui tap View > /dev/null 2>&1; sleep 1
        tadb shell input keyevent KEYCODE_ESCAPE; sleep 1
        tadb shell input keycombination KEYCODE_CTRL_LEFT KEYCODE_ALT_LEFT KEYCODE_T
        tui wait 'Run all' 6 && break
    done
    tui has 'Run all' || { say "FAIL: no test explorer"; tshot tablet-0-failed; return 1; }
    tshot tablet-1-before
    local t0 status seen_running=0 final=""
    t0="$(now)"
    tui tap 'Run all' > /dev/null
    for _ in $(seq 1 150); do
        status="$(tui text 'Task status' | head -1)"
        if [ "$seen_running" = 0 ] && echo "$status" | grep -qi 'running'; then
            seen_running=1; out tablet_first_running_seconds "$(since "$t0")"
            tui tap Tasks > /dev/null 2>&1; sleep 1; tshot tablet-2-streaming
        fi
        if echo "$status" | grep -qiE 'exit code|ended|finished|stopped|not run'; then final="$status"; break; fi
        sleep 1
    done
    local secs; secs="$(since "$t0")"
    tui tap Tasks > /dev/null 2>&1; sleep 1
    tui dump > "$ev/tablet-tasks-tree.txt"
    tshot tablet-3-tasks-panel
    tui tap Tests > /dev/null 2>&1; sleep 1
    tshot tablet-4-tests-panel
    tui text 'Test summary' > "$ev/tablet-summary.txt"
    tui dump > "$ev/tablet-tree.txt"
    tablet_pull_log tablet
    out tablet_remote "$([ -n "${TABLET_TUNNEL:-}" ] && echo tunnel || echo https)"
    out tablet_task_status "${final:-none}"
    out tablet_seconds "$secs"
    out tablet_summary "$(head -1 "$ev/tablet-summary.txt")"
    out tablet_path "$(grep -E 'path (to|from)' "$ev/tablet-node.log" | tail -1 | sed -E 's/.*path (to|from) [0-9a-f]+: (relay|direct).*/\2/')"
    vps_as "$vps_dir/stop-node.sh" >/dev/null
    echo "$final" | grep -q 'exit code 0' && echo "$final" | grep -q 'vps'
}

tablet_palette() { # the command palette: Ctrl+Shift+P, the text to filter by, the label of the row to tap
    tui tap View > /dev/null 2>&1; sleep 1
    tadb shell input keyevent KEYCODE_ESCAPE; sleep 1
    tadb shell input keycombination KEYCODE_CTRL_LEFT KEYCODE_SHIFT_LEFT KEYCODE_P; sleep 1
    tadb shell input text "$1"; sleep 1
    # Enter goes to the on-screen keyboard that the field raised, so the row of the answer is tapped instead.
    tui tap "$2" > /dev/null 2>&1
}

tablet_file() { tadb exec-out cat "$tfiles/workspace/$1" 2>/dev/null | tr -d '\r'; }

do_tablet_handover() {
    # MZ1 -> tablet: node A here writes a file in its session and stops; the app on the tablet opens the session.
    # tablet -> MZ1: a file is typed and saved in the app, the session is released from the palette; node B here opens it.
    local tablet_remote a="$work/tho-a" b="$work/tho-b" log_a="$ev/tablet-handover-a.txt" log_b="$ev/tablet-handover-b.txt" t0 t1 marker1 marker2 pa
    trap tablet_cleanup RETURN
    if [ -n "${TABLET_TUNNEL:-}" ]; then
        tablet_tunnel || return 1
        tablet_remote="http://127.0.0.1:$tport/repo.git"
    else
        tablet_remote="$remote"
        git_remote ls-remote "$remote" 2>/dev/null | awk '/refs\/taco\// && !/\/peers$/ {print $2}' \
            | while read -r ref; do git_remote -C "$work/proj" push -q "$remote" ":$ref" >&2 || true; done
    fi
    rm -rf "$a" "$b" "$work/tho-gdir"; mkdir -p "$work/tho-gdir"
    cp "$work/gm/device.key" "$work/gm/group.key" "$work/gm/group.state" "$work/tho-gdir/"
    git_remote clone -q "$tablet_remote" "$a" 2>/dev/null && git -C "$a" checkout -q main || { say "FAIL: clone"; return 1; }
    "$node" run --group-dir "$work/tho-gdir" --name mz1-session --form-factor laptop --relay "$relay" \
        --repo "$a" --session-remote "$tablet_remote" > "$log_a" 2>&1 &
    pa=$!
    for _ in $(seq 1 30); do grep -q 'session: open' "$log_a" && break; sleep 1; done
    marker1="from-mz1-$(date +%s)"
    printf '%s\n' "$marker1" > "$a/handover-a.txt"
    sleep 3
    t0="$(now)"
    kill -INT "$pa" 2>/dev/null; wait "$pa" 2>/dev/null
    out mz1_lease_released "$(grep -q 'lease released' "$log_a" && echo yes || echo no)"
    tablet_start || return 1
    local got=no
    for _ in $(seq 1 60); do
        [ "$(tablet_file handover-a.txt)" = "$marker1" ] && { got=yes; break; }
        sleep 1
    done
    out mz1_to_tablet_file_arrived "$got"
    local got1="$got"
    out mz1_to_tablet_seconds "$(since "$t0")"
    tshot tablet-5-after-mz1-handover
    tablet_pull_log tablet-handover
    # The other way: type in the app, save, release.
    marker2="fromtablet$(date +%s)"
    tui tap src > /dev/null 2>&1; sleep 1
    tui tap lib.rs > /dev/null 2>&1; sleep 2
    tadb shell input tap 1100 300; sleep 1
    tadb shell input text "//%s$marker2%s"; sleep 1
    tui tap Save > /dev/null 2>&1; sleep 3
    tshot tablet-6-typed-and-saved
    tablet_palette release 'Release session'
    tui wait 'released' 20 > /dev/null 2>&1
    sleep 2
    tshot tablet-7-released
    t1="$(now)"
    git_remote clone -q "$tablet_remote" "$b" 2>/dev/null && git -C "$b" checkout -q main || { say "FAIL: clone"; return 1; }
    "$node" run --group-dir "$work/tho-gdir" --name mz1-session --form-factor laptop --relay "$relay" \
        --repo "$b" --session-remote "$tablet_remote" > "$log_b" 2>&1 &
    pa=$!
    got=no
    for _ in $(seq 1 60); do grep -q "$marker2" "$b/src/lib.rs" 2>/dev/null && { got=yes; break; }; sleep 1; done
    out tablet_to_mz1_file_arrived "$got"
    out tablet_to_mz1_seconds "$(since "$t1")"
    out mz1_opened "$(grep -q 'session: open' "$log_b" && echo yes || echo no)"
    kill -INT "$pa" 2>/dev/null; wait "$pa" 2>/dev/null
    [ "$got1" = yes ] && [ "$got" = yes ]
}

# --- the ref ------------------------------------------------------------------------------------

do_peers_ref() {
    local bare="$work/peers-check.git" name
    rm -rf "$bare"; git init -q --bare "$bare"
    name="$(git_remote ls-remote "$remote" | awk '/refs\/taco\/.*\/peers/ {print $2}')"
    [ -n "$name" ] || { out peers_ref none; return 1; }
    git_remote -C "$bare" fetch -q "$remote" "$name:$name" || return 1
    local blob="$ev/peers-ref.bin"
    git -C "$bare" cat-file blob "$name" > "$blob"
    out peers_ref present
    out peers_ref_bytes "$(wc -c < "$blob" | tr -d ' ')"
    out peers_ref_format "$(head -c 21 "$blob" | tr -d '\n' | sed 's/age-encryption.org\/v1/age/;t;s/.*/other/')"
    out peers_ref_readable_addresses "$(strings "$blob" | grep -ciE 'relay|https?://|[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+')"
}

case "${1:-all}" in
    install) do_install ;;
    tasks) do_tasks "${2:-auto}" ;;
    handover) do_handover ;;
    browser) do_browser ;;
    peers-ref) do_peers_ref ;;
    tablet) do_tablet ;;
    tablet-handover) do_tablet_handover ;;
    stop) vps_as "$vps_dir/stop-node.sh" ;;
    clean) vps_as "$vps_dir/stop-node.sh" >/dev/null; vps "rm -rf $vps_dir" && out cleaned yes ;;
    all)
        status=0
        do_tasks auto || status=1
        do_tasks relay || status=1
        do_handover || status=1
        [ -n "${SKIP_BROWSER:-}" ] || do_browser || status=1
        do_peers_ref || status=1
        vps_as "$vps_dir/stop-node.sh" >&2
        exit "$status"
        ;;
    *) say "usage: $0 install|tasks [auto|relay]|handover|browser|tablet|tablet-handover|peers-ref|all|stop|clean"; exit 2 ;;
esac
