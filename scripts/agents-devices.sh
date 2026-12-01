#!/usr/bin/env bash
# The check of alpha criterion 4 on real devices: an agent works on a node, its permission request
# arrives on the tablet or in the Windows VM, the change is reviewed in the diff view and accepted.
# Meant for LAPTOP-MZ1 (see scripts/acceptance-android.sh and scripts/windows-vm/README.md for the
# devices). Everything lives in $AGENTS_RUN (default ~/agents-ui-run): a fake crate, a group of
# three devices (the node `mz1`, `tablet`, `vm`), the worktrees of the agents and the logs.
#
#   scripts/agents-devices.sh setup            the crate, the group, machine.toml, the Claude Code adapter
#   scripts/agents-devices.sh node start|stop  the headless node that hosts the agents (--agent fake for the scripted one)
#   scripts/agents-devices.sh agent [kind]     starts an agent on a small task and waits for its request (kind: claude, fake)
#   scripts/agents-devices.sh android          installs the APK built by scripts/acceptance-android.sh-style
#                                              `cargo ndk` (see below), copies the group into the app, runs the feature
#   scripts/agents-devices.sh windows          cross-builds taco.exe, runs it in the VM with the group, runs the feature
#
# The feature is tests/features/agent_devices.feature (tag @agents-device). The report (a screenshot
# per step that asks for one, the tree of a failure) goes to $AGENTS_RUN/report-<device>-<time>/.
#
# Claude Code: the agent kind `claude` starts the ACP adapter `@agentclientprotocol/claude-agent-acp`
# (Apache-2.0) from $AGENTS_RUN/acp, installed by `setup` with npm. It runs Claude Code, which has to be
# signed in on this machine already (`claude auth status`); this script never signs in. Run `claude` once
# in a terminal and use /login if it is not.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
run="${AGENTS_RUN:-$HOME/agents-ui-run}"
tgt="${CARGO_TARGET_DIR:-$repo/target}"
node="$tgt/debug/taco-node"
port="${AGENTS_NODE_PORT:-7391}"
lan_ip="${AGENTS_LAN_IP:-$(hostname -I | awk '{print $1}')}"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export PKG_CONFIG_PATH="$HOME/fc-prefix/pkgconfig:${PKG_CONFIG_PATH:-}"

build_node() {
    (cd "$repo" && cargo build -q -j4 -p taco-node-runner --bin taco-node --bin taco-fake-agent --example agents_probe) || exit 1
}

probe() { "$tgt/debug/examples/agents_probe" --group-dir "$run/group-vm" "$@" 2>&1 | grep -v '^peer line\|^capab\|^shutting\|^node \|^hosting\|^chosen\|^dropped'; }

setup() {
    build_node
    mkdir -p "$run/acp"
    [ -d "$run/acp/node_modules/@agentclientprotocol/claude-agent-acp" ] \
        || npm install --prefix "$run/acp" @agentclientprotocol/claude-agent-acp
    rm -rf "$run/demo-crate" "$run/group-mz1" "$run/group-tablet" "$run/group-vm" "$run/worktrees"
    mkdir -p "$run/demo-crate/src"
    (
        cd "$run/demo-crate" || exit 1
        printf '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n' > Cargo.toml
        printf '/// Adds two numbers.\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n/// Tells whether a number is even.\npub fn is_even(n: i32) -> bool {\n    n %% 2 == 0\n}\n' | sed 's/%%/%/' > src/lib.rs
        printf 'target\nCargo.lock\n' > .gitignore
        git init -q -b main && git add . && git -c user.name=Demo -c user.email=demo@example.invalid commit -q -m "demo crate"
    )
    "$node" init --group-dir "$run/group-mz1" --name mz1 > /dev/null
    for dev in tablet vm; do
        id="$("$node" device --group-dir "$run/group-$dev" | tail -1 | awk '{print $NF}')"
        "$node" enroll --group-dir "$run/group-mz1" --device "$id" --name "$dev" > /dev/null
    done
    for dev in tablet vm; do cp "$run/group-mz1/group.state" "$run/group-$dev/group.state"; done
    mz1="$("$node" id --group-dir "$run/group-mz1" | tail -1 | awk '{print $NF}')"
    for dev in tablet vm; do echo "$mz1 addr=$lan_ip:$port" > "$run/group-$dev/peers.txt"; done
    cat > "$run/group-mz1/machine.toml" <<EOF
[agents]
worktrees = "$run/worktrees"
[agents.repos]
demo = "$run/demo-crate"
[agents.kinds.claude]
program = "node"
args = ["$run/acp/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"]
[agents.kinds.fake]
program = "$tgt/debug/taco-fake-agent"
EOF
    echo "set up in $run; the node is mz1 at $lan_ip:$port"
}

node_cmd() {
    case "${1:-}" in
    start)
        build_node
        cd "$run" || exit 1
        # Its own session and no inherited pipes, so a caller that reads our output does not wait for the node.
        setsid "$node" run --group-dir "$run/group-mz1" --bind "0.0.0.0:$port" --relay none --name mz1 \
            --form-factor laptop > "$run/node-mz1.log" 2>&1 < /dev/null &
        echo $! > "$run/node-mz1.pid"
        sleep 2
        echo "node started, pid $(cat "$run/node-mz1.pid")"
        ;;
    stop) kill "$(cat "$run/node-mz1.pid")" 2>/dev/null && echo "node stopped" ;;
    *) echo "node start|stop"; exit 2 ;;
    esac
}

agent_cmd() {
    kind="${1:-claude}"
    name="$kind-$(date +%H%M%S)"
    task="Add a unit test for the function add in src/lib.rs. Only edit src/lib.rs."
    [ "$kind" = fake ] && task="edit src/lib.rs pub fn add(a: i32, b: i32) -> i32 { a + b }"
    probe start "$name" "$kind" demo "$task" || exit 1
    for _ in $(seq 1 60); do
        probe approvals | grep -q "^#" && { probe approvals | grep "^#"; return 0; }
        sleep 2
    done
    echo "no request arrived in two minutes"; exit 1
}

android() {
    adb() { flock "$HOME/tablet.lock" adb "$@"; }
    pkg=pl.taco.editor
    apk="$repo/apps/taco/android/app/build/outputs/apk/debug/app-debug.apk"
    [ -f "$apk" ] || { echo "build the APK first: cargo ndk -t arm64-v8a -o apps/taco/android/app/src/main/jniLibs build -p taco-editor --release --features automation && (cd apps/taco/android && gradle assembleDebug)"; exit 1; }
    out="$run/report-tablet-$(date +%H%M%S)"; mkdir -p "$out"
    # The app's own group directory is replaced for this run; the old one is kept in $run/tablet-node-backup.
    mkdir -p "$run/tablet-node-backup"
    if [ ! -f "$run/tablet-node-backup/done" ]; then
        for f in device.key group.state peers.txt; do adb exec-out "run-as $pkg cat files/node/$f" > "$run/tablet-node-backup/$f"; done
        touch "$run/tablet-node-backup/done"
    fi
    adb install -r "$apk" > /dev/null
    adb shell am force-stop "$pkg"
    for f in device.key group.state peers.txt; do
        adb push -q "$run/group-tablet/$f" "/data/local/tmp/agents-$f"
        adb shell "run-as $pkg cp /data/local/tmp/agents-$f files/node/$f; rm /data/local/tmp/agents-$f"
    done
    token="$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    seed="$(mktemp -d)/demo"
    (cd "$repo" && cargo run -q -p taco-acceptance --example seed -- "$seed" --fake-lsp) || exit 1
    adb shell am start -n "$pkg/.MainActivity" > /dev/null; sleep 5; adb shell am force-stop "$pkg"
    adb shell "rm -rf /sdcard/Android/data/$pkg/files/workspace"
    bash "$repo/scripts/android-push.sh" "$seed" workspace
    adb shell am start -S -n "$pkg/.MainActivity" --es automation "127.0.0.1:7879" --es automation_token "$token" > /dev/null
    sleep 8
    adb forward tcp:7879 tcp:7879
    trap 'adb forward --remove tcp:7879; adb shell am force-stop "$pkg"' EXIT
    (cd "$repo" && TACO_DRIVER=remote TACO_PLATFORM=android TACO_REMOTE_ADDR="127.0.0.1:7879" TACO_REMOTE_TOKEN="$token" \
        TACO_WAIT_SECONDS="${TACO_WAIT_SECONDS:-120}" TACO_REPORT_DIR="$out" \
        cargo test -j4 -p taco-acceptance --test acceptance -- --tags @agents-device) 2>&1 | tail -40
    echo "report: $out"
}

windows() {
    vm="${WINVM_NAME:-taco-win11}"; vmport="${WINVM_SSH_PORT:-2223}"; key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
    export LIBVIRT_DEFAULT_URI=qemu:///session
    # ring needs clang-cl, llvm-ar and llvm-lib for the Windows target (links to the NDK's LLVM in app2-bin).
    command -v clang-cl > /dev/null || for d in "$HOME/app2-bin" /usr/lib64/rocm/llvm/bin; do
        [ -x "$d/clang-cl" ] && { PATH="$PATH:$d"; break; }
    done
    sshopts=(-i "$key" -p "$vmport" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
    vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
    vmscp() { scp -q -i "$key" -P "$vmport" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }
    out="$run/report-vm-$(date +%H%M%S)"; mkdir -p "$out"
    started=0; tunnel=""
    finish() {
        [ -n "$tunnel" ] && kill "$tunnel" 2>/dev/null
        vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-agents /F | Out-Null' > /dev/null 2>&1
        if [ "$started" = 1 ]; then
            vmssh 'shutdown /s /t 0' > /dev/null 2>&1 || virsh shutdown "$vm" > /dev/null 2>&1
        fi
    }
    trap finish EXIT
    (cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" \
        cargo xwin build -j4 --release --target x86_64-pc-windows-msvc -p taco-editor --bin taco --features automation) || { echo "FAIL: build"; exit 1; }
    exe="$tgt/x86_64-pc-windows-msvc/release/taco.exe"
    if [ "$(virsh domstate "$vm" 2>/dev/null)" != "running" ]; then
        virsh start "$vm" > /dev/null || { echo "FAIL: cannot start $vm"; exit 1; }
        started=1
    fi
    for _ in $(seq 1 90); do vmssh 'exit 0' 2> /dev/null && break; sleep 5; done
    vmssh 'while (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Sleep -Seconds 2 }' || true
    token="$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    seed="$(mktemp -d)/demo"
    (cd "$repo" && TACO_DEMO_SHELL=cmd.exe cargo run -q -p taco-acceptance --example seed -- "$seed" --fake-lsp) || exit 1
    vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; Remove-Item -Recurse -Force C:\taco\agents -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\agents\config\node | Out-Null' > /dev/null
    vmscp "$exe" "taco@127.0.0.1:C:/taco/taco.exe" || { echo "FAIL: scp exe"; exit 1; }
    vmscp -r "$seed" "taco@127.0.0.1:C:/taco/agents/" || exit 1
    for f in device.key group.state peers.txt; do vmscp "$run/group-vm/$f" "taco@127.0.0.1:C:/taco/agents/config/node/$f" || exit 1; done
    cmd="$(mktemp)"
    printf '@echo off\r\nset TACO_AUTOMATION=127.0.0.1:7878\r\nset TACO_AUTOMATION_TOKEN=%s\r\nset TACO_CONFIG_DIR=C:\\taco\\agents\\config\r\nstart "" C:\\taco\\taco.exe C:\\taco\\agents\\demo\r\n' "$token" > "$cmd"
    vmscp "$cmd" "taco@127.0.0.1:C:/taco/agents.cmd" || exit 1
    vmssh "schtasks /Create /TN taco-agents /TR 'C:\taco\agents.cmd' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-agents | Out-Null" > /dev/null 2>&1
    sleep 12
    ssh "${sshopts[@]}" -N -L "127.0.0.1:17879:127.0.0.1:7878" taco@127.0.0.1 &
    tunnel=$!
    sleep 2
    (cd "$repo" && TACO_DRIVER=remote TACO_PLATFORM=windows TACO_REMOTE_ADDR="127.0.0.1:17879" TACO_REMOTE_TOKEN="$token" \
        TACO_WAIT_SECONDS="${TACO_WAIT_SECONDS:-120}" TACO_REPORT_DIR="$out" \
        cargo test -j4 -p taco-acceptance --test acceptance -- --tags @agents-device) 2>&1 | tail -40
    virsh screenshot "$vm" --file "$out/vm-final.ppm" > /dev/null 2>&1 && command -v magick > /dev/null && magick "$out/vm-final.ppm" "$out/vm-final.png" && rm -f "$out/vm-final.ppm"
    echo "report: $out"
}

case "${1:-}" in
setup) setup ;;
node) shift; node_cmd "$@" ;;
agent) shift; agent_cmd "$@" ;;
android) android ;;
windows) windows ;;
*) sed -n 2,26p "$0"; exit 2 ;;
esac
