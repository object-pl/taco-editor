#!/usr/bin/env bash
# The check of Taco over the real internet (docs/internet-check/README.md): a headless node on a
# machine on another network (a VPS), another node on this machine, and the git remote that is the meeting
# point of the group. Meant for LAPTOP-MZ1, which has the tablet on adb, a browser and ssh to the VPS.
#
#   scripts/internet-check.sh install       copy taco-node to the VPS, make the group, push the demo crate
#   scripts/internet-check.sh tasks [auto|relay]
#                                           `cargo test` announced here, pinned to the node on the VPS
#   scripts/internet-check.sh handover      a session written here is opened by the node on the VPS
#   scripts/internet-check.sh browser       the web build in headless Chromium here, a node on the VPS
#   scripts/internet-check.sh peers-ref     what the git host holds in refs/taco/<group>/peers
#   scripts/internet-check.sh all           the four checks above, then `stop`
#   scripts/internet-check.sh stop          stop the node on the VPS (nothing else is left running)
#   scripts/internet-check.sh clean         remove everything of the check from the VPS
#
# Every check prints lines `key=value` on stdout (what tests/features/internet.feature reads) and the
# log of what happened on stderr; the raw output of each run is kept in $WORK/ev.
#
# Environment (nothing has a default that names a real machine or account):
#   VPS_SSH          how to reach the VPS as a user that may `sudo -u $VPS_USER`, e.g. root@host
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
vps_ssh="${VPS_SSH:?VPS_SSH is not set}"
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
    t0="$(now)"
    (cd "$repo/tests/web" && [ -d node_modules ] || npm install --no-audit --no-fund >&2)
    mkdir -p "$ev/shots"
    (cd "$repo/tests/web" && timeout 280 node smoke.mjs --browser chromium --url "http://127.0.0.1:$port/" \
        --code-file "$ev/pair.code" --project "$vps_dir/webproject" --project-ssh "$vps_ssh" --out "$ev/shots") > "$ev/browser.txt" 2>&1
    local code=$?
    kill "$http_pid" 2>/dev/null
    out browser_exit "$code"
    out browser_seconds "$(since "$t0")"
    out browser_saved "$(grep -q 'saved: the file on the node has the typed text' "$ev/browser.txt" && echo yes || echo no)"
    out browser_problems "$(sed -nE 's/.*rust-analyzer reported ([0-9]+) problem.*/\1/p' "$ev/browser.txt" | tail -1)"
    vps_as "$vps_dir/stop-node.sh" >/dev/null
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
    *) say "usage: $0 install|tasks [auto|relay]|handover|browser|peers-ref|all|stop|clean"; exit 2 ;;
esac
