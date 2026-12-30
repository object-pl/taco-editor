#!/usr/bin/env bash
# Alpha criterion 3 with the Windows VM as the node that runs `cargo test`: the tray node in the VM
# (taco-tray, the node as a Windows tray process) runs a fake crate announced from this Linux host
# by a headless taco-node. Run 1 lets the tests end: the output streams while it runs and the
# failed test is listed. Run 2 sends Ctrl+C (SIGINT) to the announcer while the long test runs.
#
#   scripts/windows-vm-cargo-test.sh [--no-build] [--keep-running] [--tablet]
#
# With --tablet the announcer is the Taco app on the Galaxy Tab (package pl.taco.editor) instead of a
# headless node: the same VM node runs `cargo test` of the same crate, and the example `device_tasks`
# of taco-acceptance drives the app (output while it streams, the failed test with its line, Ctrl+C)
# and takes the screenshots. The tablet reaches the VM through a UDP forward of this host on all
# interfaces (QEMU user networking has no address of its own on the LAN): the tablet's peers.txt says
# `<vm id> addr=<LAN address of this host>:2224`. The VM answers to the tablet's address by NAT.
#
# The snapshot is fetched from a git server on this host through loopback ports: the session code refuses
# plain `http://` to anything but loopback (docs/security.md), so every machine reaches the server as
# `http://127.0.0.1:$http_port/...`: this host directly, the VM through an ssh reverse forward
# (`ssh -R`, opened by the script), the tablet through `adb reverse`.
# Needs the APK (cargo ndk + gradle, as scripts/device-tasks-check.sh) unless --no-build. Every adb
# call takes `flock ~/tablet.lock`; only pl.taco.editor is touched. Results: $CARGO_TARGET_DIR/windows-vm/cargo-test-tablet/.
#
# Same host and VM as scripts/windows-vm-tray.sh (see scripts/windows-vm/README.md). The first run
# installs Rust in the VM (rustup, internet in the VM, about 5 minutes) and the Windows SDK and C
# runtime libraries that cargo-xwin downloaded on this host, because the VM has no Visual Studio:
# cargo links with rust-lld (lld-link flavor) against C:\taco\xwin. Results go to
# $CARGO_TARGET_DIR/windows-vm/cargo-test/ (announce-1.txt, announce-2.txt, node.log, tray-*.png).
# Fake data only.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
xwin="${XWIN_DIR:-$HOME/.cache/cargo-xwin/xwin}"
build=1; tablet=0; keep="${WINVM_KEEP:-0}"
for a in "$@"; do
    case "$a" in
        --no-build) build=0 ;;
        --keep-running) keep=1 ;;
        --tablet) tablet=1 ;;
    esac
done
export LIBVIRT_DEFAULT_URI=qemu:///session
export PATH="$HOME/app2-bin:$HOME/.cargo/bin:$PATH"

target="${CARGO_TARGET_DIR:-$repo/target}"
out="$target/windows-vm/cargo-test"
[ "$tablet" = 1 ] && out="$target/windows-vm/cargo-test-tablet"
mkdir -p "$out"
win="$target/x86_64-pc-windows-msvc/release"
host_node="${HOST_NODE:-$target/debug/taco-node}"
host_port=2231
vm_port=2224
http_port=9420
fail=0
started=0
pids=()

sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no
    -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }
# Makes `127.0.0.1:PORT` in the VM reach `127.0.0.1:PORT` on this host (an ssh reverse forward), so that
# the VM fetches a snapshot from the git server here by a loopback URL, which the session code accepts.
open_tunnel() {
    ssh "${sshopts[@]}" -N -o ExitOnForwardFailure=yes -R "$1:127.0.0.1:$1" taco@127.0.0.1 &
    pids+=($!)
    for _ in $(seq 1 20); do
        vmssh "(Test-NetConnection 127.0.0.1 -Port $1 -WarningAction SilentlyContinue).TcpTestSucceeded" 2>/dev/null | grep -q True && return 0
        sleep 1
    done
    return 1
}

work="$(mktemp -d)"
finish() {
    for p in "${pids[@]}"; do kill "$p" 2>/dev/null; done
    if [ "$tablet" = 1 ]; then
        adb forward --remove "tcp:$aport" >/dev/null 2>&1
        adb reverse --remove "tcp:$http_port" >/dev/null 2>&1
        adb shell am force-stop "$pkg" >/dev/null 2>&1
    fi
    rm -rf "$work"
    vmssh 'Stop-Process -Name taco-tray -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-tray /F | Out-Null' >/dev/null 2>&1
    if [ "$started" = 1 ] && [ "$keep" != 1 ]; then
        echo "shutting the VM down"
        vmssh 'shutdown /s /t 0' >/dev/null 2>&1 || virsh shutdown "$vm" >/dev/null 2>&1
        for _ in $(seq 1 30); do
            [ "$(virsh domstate "$vm" 2>/dev/null)" = "shut off" ] && break
            sleep 2
        done
        [ "$(virsh domstate "$vm" 2>/dev/null)" = "shut off" ] || virsh destroy "$vm" >/dev/null 2>&1
    fi
}
trap finish EXIT

# Tablet mode: the app with the `automation` feature, installed on the tablet (cargo ndk, gradle, adb).
pkg=pl.taco.editor
cfg=/sdcard/Android/data/$pkg/files/cfg
aport=7878
host_ip="${HOST_IP:-$(hostname -I | awk '{print $1}')}"
adb() { flock "$HOME/tablet.lock" adb "$@"; }
build_tablet_app() {
    echo "== build the app"
    if [ -d /home/linuxbrew/.linuxbrew/opt/openjdk@21 ]; then
        export JAVA_HOME=/home/linuxbrew/.linuxbrew/opt/openjdk@21
        export PATH="$JAVA_HOME/bin:/home/linuxbrew/.linuxbrew/bin:$PATH"
    fi
    export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}" ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}"
    export PKG_CONFIG_PATH="${PKG_CONFIG_PATH:-$HOME/fc-prefix/pkgconfig}"
    (cd "$repo" && cargo ndk -t arm64-v8a -o apps/taco/android/app/src/main/jniLibs build -j4 -p taco-editor --release \
        --features automation && (cd apps/taco/android && gradle assembleDebug -q)) || { echo "FAIL: apk"; return 1; }
    (cd "$repo" && cargo build -j4 -p taco-acceptance --example device_tasks) || { echo "FAIL: device_tasks"; return 1; }
}

if [ "$build" = 1 ]; then
    echo "== build"
    (cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" \
        cargo xwin build -j4 --release --target x86_64-pc-windows-msvc -p taco-tray -p taco-node-runner \
        --bin taco-tray --bin taco-node) || { echo "FAIL: windows build"; exit 1; }
    if [ -z "${HOST_NODE:-}" ]; then
        (cd "$repo" && cargo build -j4 -p taco-node-runner --bin taco-node) || { echo "FAIL: host build"; exit 1; }
    fi
    if [ "$tablet" = 1 ]; then
        build_tablet_app || exit 1
    fi
fi

echo "== vm"
if [ "$(virsh domstate "$vm" 2>/dev/null)" != "running" ]; then
    virsh start "$vm" >/dev/null || { echo "FAIL: cannot start $vm"; exit 1; }
    started=1
fi
up=0
for _ in $(seq 1 90); do
    if vmssh 'exit 0' 2>/dev/null; then up=1; break; fi
    sleep 5
done
[ "$up" = 1 ] || { echo "FAIL: no ssh to the VM within 7 minutes"; exit 1; }
vmssh 'while (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Sleep -Seconds 2 }' || true

echo "== rust in the VM"
if ! vmssh 'if (Test-Path C:\taco\rust\cargo\bin\cargo.exe) { exit 0 } else { exit 1 }' 2>/dev/null; then
    cat > "$work/rust.ps1" <<'EOF'
$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force C:\taco\rust | Out-Null
$env:RUSTUP_HOME = 'C:\taco\rust\rustup'
$env:CARGO_HOME = 'C:\taco\rust\cargo'
if (-not (Test-Path C:\taco\rust\rustup-init.exe)) {
    Invoke-WebRequest -UseBasicParsing https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe -OutFile C:\taco\rust\rustup-init.exe
}
& C:\taco\rust\rustup-init.exe -y --profile minimal --default-toolchain stable --no-modify-path 2>&1 | Out-Null
& C:\taco\rust\cargo\bin\cargo.exe --version
EOF
    vmscp "$work/rust.ps1" "taco@127.0.0.1:C:/taco/rust.ps1" || { echo "FAIL: scp rust.ps1"; exit 1; }
    vmssh 'powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\rust.ps1' || { echo "FAIL: rustup"; exit 1; }
fi
if ! vmssh 'if (Test-Path C:\taco\xwin\sdk\lib\um\x86_64\kernel32.lib) { exit 0 } else { exit 1 }' 2>/dev/null; then
    (cd "$xwin" && find crt/lib/x86_64 sdk/lib/ucrt/x86_64 sdk/lib/um/x86_64 -type f -print0 | tar czf "$work/xwin-libs.tgz" --null -T -) \
        || { echo "FAIL: no xwin libraries in $xwin"; exit 1; }
    vmscp "$work/xwin-libs.tgz" "taco@127.0.0.1:C:/taco/xwin-libs.tgz" || { echo "FAIL: scp libs"; exit 1; }
    vmssh 'New-Item -ItemType Directory -Force C:\taco\xwin | Out-Null; tar xzf C:\taco\xwin-libs.tgz -C C:\taco\xwin; Remove-Item C:\taco\xwin-libs.tgz' >/dev/null
fi
# The user environment of the tray: cargo on the PATH, the toolchain's rust-lld as the linker and the
# libraries it links against. A scheduled task starts with the environment of the user.
cat > "$work/env.ps1" <<'EOF'
$cargo = 'C:\taco\rust\cargo'
$lld = (Get-ChildItem 'C:\taco\rust\rustup\toolchains' -Recurse -Filter rust-lld.exe | Select-Object -First 1).FullName
$p = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($p -notlike "*$cargo\bin*") { [Environment]::SetEnvironmentVariable('Path', "$p;$cargo\bin", 'User') }
[Environment]::SetEnvironmentVariable('RUSTUP_HOME', 'C:\taco\rust\rustup', 'User')
[Environment]::SetEnvironmentVariable('CARGO_HOME', $cargo, 'User')
[Environment]::SetEnvironmentVariable('LIB', 'C:\taco\xwin\crt\lib\x86_64;C:\taco\xwin\sdk\lib\um\x86_64;C:\taco\xwin\sdk\lib\ucrt\x86_64', 'User')
$lldToml = $lld -replace '\\', '/'
@"
[target.x86_64-pc-windows-msvc]
linker = "$lldToml"
rustflags = ["-C", "linker-flavor=lld-link", "-C", "target-feature=+crt-static"]
"@ | Set-Content -Encoding ASCII "$cargo\config.toml"
"linker: $lld"
EOF
vmscp "$work/env.ps1" "taco@127.0.0.1:C:/taco/env.ps1" || { echo "FAIL: scp env.ps1"; exit 1; }
vmssh 'powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\env.ps1' || { echo "FAIL: environment"; exit 1; }

echo "== copy"
vmssh 'Stop-Process -Name taco-tray -Force -ErrorAction SilentlyContinue; Remove-Item -Recurse -Force C:\taco\node -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\node | Out-Null' >/dev/null
vmscp "$win/taco-tray.exe" "$win/taco-node.exe" "taco@127.0.0.1:C:/taco/" || { echo "FAIL: scp"; exit 1; }
vmssh 'netsh advfirewall firewall delete rule name=taco-tray | Out-Null; netsh advfirewall firewall add rule name=taco-tray dir=in action=allow protocol=UDP localport=2224 | Out-Null' >/dev/null 2>&1

echo "== group"
group="$work/group"
"$host_node" init --group-dir "$group" --name host --recovery-code-file "$group.code" >/dev/null || { echo "FAIL: init"; exit 1; }
vmid="$(vmssh 'C:\taco\taco-node.exe device --group-dir C:\taco\node' | tr -d '\r' | awk '{print $NF}')"
[ -n "$vmid" ] || { echo "FAIL: no device id from the VM"; exit 1; }
"$host_node" enroll --group-dir "$group" --device "$vmid" --name vm >/dev/null || { echo "FAIL: enroll"; exit 1; }
vmscp "$group/group.state" "taco@127.0.0.1:C:/taco/node/group.state" || { echo "FAIL: scp group.state"; exit 1; }
hostid="$("$host_node" id --group-dir "$group")"
printf '%s addr=127.0.0.1:%s\n' "$vmid" "$vm_port" > "$group/peers.txt"
printf '%s addr=10.0.2.2:%s\n' "$hostid" "$host_port" > "$work/peers.txt"
fwd=127.0.0.1
if [ "$tablet" = 1 ]; then
    # The tablet is the second device of the group; the VM learns its address once the app is up.
    : > "$work/peers.txt"
    fwd=""
    tablet_id="$("$host_node" device --group-dir "$work/tablet" | awk '{print $NF}')"
    "$host_node" enroll --group-dir "$group" --device "$tablet_id" --name tablet >/dev/null || { echo "FAIL: enroll tablet"; exit 1; }
    cp "$group/group.state" "$work/tablet/group.state"
    vmscp "$group/group.state" "taco@127.0.0.1:C:/taco/node/group.state" || { echo "FAIL: scp group.state"; exit 1; }
fi
vmscp "$work/peers.txt" "taco@127.0.0.1:C:/taco/node/peers.txt" || { echo "FAIL: scp peers"; exit 1; }
# A forward left by the other mode (loopback or all interfaces) would stop the new one from binding.
for old in 127.0.0.1 ""; do
    virsh qemu-monitor-command "$vm" --hmp "hostfwd_remove hn0 udp:$old:$vm_port" >/dev/null 2>&1
done
virsh qemu-monitor-command "$vm" --hmp "hostfwd_add hn0 udp:$fwd:$vm_port-:$vm_port" || { echo "FAIL: hostfwd"; exit 1; }

echo "== tray"
tray_cmd="C:\taco\taco-tray.exe run --group-dir C:\taco\node --name vm --relay none --bind 0.0.0.0:$vm_port --form-factor desktop"
vmssh "schtasks /Create /TN taco-tray /TR '$tray_cmd' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-tray | Out-Null" >/dev/null 2>&1
for _ in $(seq 1 60); do
    vmssh 'if (Test-Path C:\taco\node\node.log) { exit 0 } else { exit 1 }' 2>/dev/null && break
    sleep 1
done
vmssh 'if (Get-Process taco-tray -ErrorAction SilentlyContinue) { exit 0 } else { exit 1 }' 2>/dev/null \
    && echo "taco-tray is running in the VM" || { echo "FAIL: taco-tray is not running"; fail=1; }

# A crate with a passing test, a failing one and one that sleeps a minute (Ctrl+C is for that one).
write_crate() { # dir
    mkdir -p "$1/src"
cat > "$1/Cargo.toml" <<'EOF'
[package]
name = "demo"
version = "0.1.0"
edition = "2021"
EOF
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
    fn fails_on_purpose() {
        assert_eq!(add(2, 2), 5, "two and two");
    }

    #[test]
    fn waits_for_ctrl_c() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}
EOF
}

# The announcer is the app on the tablet; the node that runs the task is the tray node in the VM.
tablet_run() {
    apk="$repo/apps/taco/android/app/build/outputs/apk/debug/app-debug.apk"
    [ -f "$apk" ] || { echo "FAIL: no APK at $apk (run without --no-build once)"; fail=1; return; }
    adb install -r "$apk" >/dev/null || { echo "FAIL: adb install"; fail=1; return; }
    echo "== the project and its remote"
    proj="$work/demo"; write_crate "$proj"
    g() { git -C "$proj" -c user.name=Demo -c user.email=demo@example.invalid -c commit.gpgsign=false "$@"; }
    g init -q -b main && g add . && g commit -q -m seed
    mkdir -p "$work/remote"
    git init -q --bare --initial-branch=main "$work/remote/repo.git"
    git -C "$work/remote/repo.git" config http.receivepack true
    # On loopback with a fixed port: the tablet pushes the snapshot to it through `adb reverse`, the VM fetches
    # it through the ssh forward, both as 127.0.0.1:$http_port (the session code refuses plain http elsewhere).
    TACO_PORT="$http_port" python3 "$repo/crates/taco-session/tests/support/http_backend.py" "$work/remote" \
        > "$work/http.port" 2>"$work/http.err" &
    pids+=($!)
    sleep 2
    hport="$(head -1 "$work/http.port")"
    g push -q "http://127.0.0.1:$hport/repo.git" main || { echo "FAIL: push to the remote"; fail=1; return; }
    adb reverse "tcp:$http_port" "tcp:$http_port" >/dev/null || { echo "FAIL: adb reverse"; fail=1; return; }
    open_tunnel "$http_port" || { echo "FAIL: ssh tunnel to the VM"; fail=1; return; }
    remote_url="http://127.0.0.1:$http_port/repo.git"

    echo "== tablet folders"
    adb shell am force-stop "$pkg"
    adb shell "rm -rf /sdcard/Android/data/$pkg/files/workspace /sdcard/Android/data/$pkg/files/cfg"
    adb shell am start -n "$pkg/.MainActivity" >/dev/null; sleep 5; adb shell am force-stop "$pkg"
    bash "$repo/scripts/android-push.sh" "$proj" workspace
    mkdir -p "$work/cfg/identity" "$work/cfg/node"
    cp "$work/tablet/device.key" "$work/tablet/group.state" "$work/cfg/identity/"
    cp "$work/tablet/device.key" "$work/tablet/group.state" "$work/cfg/node/"
    echo "$vmid addr=$host_ip:$vm_port" > "$work/cfg/node/peers.txt"
    printf '[lsp]\nrust = "off"\n[session]\nremote = "%s"\n' "$remote_url" > "$work/cfg/machine.toml"
    adb shell "mkdir -p $cfg"
    adb push "$work/cfg/." "$cfg/" >/dev/null
    adb shell "chmod -R a+rwX $cfg" || true

    echo "== app"
    token="$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    adb shell am start -S -n "$pkg/.MainActivity" --es config "$cfg" --es automation "127.0.0.1:$aport" \
        --es automation_token "$token" >/dev/null
    sleep 8
    adb forward "tcp:$aport" "tcp:$aport"
    # The node of the tablet wrote its address; the VM needs it to send the output back.
    tablet_addr="$(adb shell "cat $cfg/node/self.addr" 2>/dev/null | tr -d '\r' | head -1)"
    echo "tablet node: ${tablet_addr:-unknown}"
    [ -n "$tablet_addr" ] || { echo "FAIL: the tablet's node has no address"; fail=1; return; }
    printf '%s %s\n' "$tablet_id" "$(echo "$tablet_addr" | sed 's/^[^ ]* //')" > "$work/vm-peers.txt"
    vmscp "$work/vm-peers.txt" "taco@127.0.0.1:C:/taco/node/peers.txt" || { echo "FAIL: scp peers"; fail=1; return; }
    sleep 5

    echo "== drive"
    shots="$out/shots"; rm -rf "$shots"; mkdir -p "$shots"
    (cd "$repo" && TACO_REMOTE_ADDR="127.0.0.1:$aport" TACO_REMOTE_TOKEN="$token" TACO_SHOTS="$shots" \
        cargo run -q -p taco-acceptance --example device_tasks) 2>&1 | tee "$out/device-tasks.txt"
    [ "${PIPESTATUS[0]}" = 0 ] || { echo "FAIL: device_tasks"; fail=1; }
    cp "$shots"/*.png "$shots"/*.txt "$out/" 2>/dev/null
}

if [ "$tablet" = 1 ]; then
    tablet_run
else
echo "== the project"
proj="$work/demo"; write_crate "$proj"
g() { git -C "$proj" -c user.name=Demo -c user.email=demo@example.invalid -c commit.gpgsign=false "$@"; }
g init -q -b main && g add . && g commit -q -m seed
mkdir -p "$work/srv"
git clone -q --bare "$proj" "$work/srv/demo.git" && git -C "$work/srv/demo.git" update-server-info
python3 -m http.server "$http_port" --bind 127.0.0.1 --directory "$work/srv" > "$work/http.log" 2>&1 &
pids+=($!)
open_tunnel "$http_port" || { echo "FAIL: ssh tunnel to the VM"; exit 1; }
head="$(git -C "$proj" rev-parse HEAD)"
printf '[[exclude]]\nkind = "test"\n' > "$group/machine.toml"

announce() { # n: runs `cargo test` on the VM, output in announce-n.txt, pid in $announce_pid
    "$host_node" run --group-dir "$group" --name host --relay none --bind "0.0.0.0:$host_port" \
        --form-factor desktop --repo "$proj" --project demo --kind test --expect 2 --snapshot "$head" \
        --remote "http://127.0.0.1:$http_port/demo.git" --announce "cargo test" --exit-when-done \
        > "$out/announce-$1.txt" 2>&1 &
    announce_pid=$!
    pids+=($announce_pid)
}
wait_for() { # what, file, pattern, seconds
    for _ in $(seq 1 "$4"); do grep -q "$3" "$2" 2>/dev/null && return 0; sleep 1; done
    echo "FAIL: no '$3' in $2 within $4 s ($1)"; fail=1; return 1
}

echo "== run 1: the tests end"
# The node in the VM may need a moment to be reachable: the announcement is repeated while nobody answers.
for attempt in 1 2 3 4 5 6; do
    announce 1
    for _ in $(seq 1 300); do
        grep -q "Compiling" "$out/announce-1.txt" 2>/dev/null && break
        kill -0 "$announce_pid" 2>/dev/null || break
        sleep 1
    done
    if kill -0 "$announce_pid" 2>/dev/null; then
        echo "output arrived: $(grep -c "" "$out/announce-1.txt") lines so far, the task is still running"
    fi
    wait "$announce_pid"; code1=$?
    grep -q "no answer" "$out/announce-1.txt" || break
    echo "attempt $attempt: no answer from the VM, again in 10 s"
    sleep 10
done
echo "announce exit: $code1"
grep -E "chosen|dropped out|ran on|exit code|FAILED|fails_on_purpose|test result" "$out/announce-1.txt" | head -12
grep -q "fails_on_purpose" "$out/announce-1.txt" || { echo "FAIL: the failed test is not in the output"; fail=1; }
[ "$code1" != 0 ] || { echo "FAIL: cargo test of a failing crate reported success"; fail=1; }

echo "== run 2: Ctrl+C while the long test runs"
# The VM may not answer the first announcement (a one-way UDP path through QEMU's user networking, see
# ROADMAP phase 7): the announcement is repeated until the long test runs, as in run 1.
for attempt in 1 2 3 4 5 6; do
    announce 2
    for _ in $(seq 1 120); do
        grep -qE "running 3 tests|no answer|no machine made an offer" "$out/announce-2.txt" 2>/dev/null && break
        kill -0 "$announce_pid" 2>/dev/null || break
        sleep 1
    done
    grep -q "running 3 tests" "$out/announce-2.txt" && break
    kill -INT "$announce_pid" 2>/dev/null; wait "$announce_pid" 2>/dev/null
    echo "attempt $attempt: the long test did not start, again in 10 s"
    sleep 10
done
wait_for "the long test" "$out/announce-2.txt" "running 3 tests" 5
sleep 5
start=$(date +%s)
kill -INT "$announce_pid" 2>/dev/null
wait "$announce_pid"; code2=$?
echo "announce exit after SIGINT: $code2, $(( $(date +%s) - start )) s after the key"
grep -E "cancel|interrupt|stopped|exit code" "$out/announce-2.txt" | head -6
[ $(( $(date +%s) - start )) -lt 40 ] || { echo "FAIL: the run took too long to stop"; fail=1; }
grep -q "test waits_for_ctrl_c ... ok" "$out/announce-2.txt" && { echo "FAIL: the 60 s test ran to its end"; fail=1; }
fi

vmscp "taco@127.0.0.1:C:/taco/node/node.log" "$out/node.log" 2>/dev/null
grep -E "running task|finished|cancel" "$out/node.log" | tail -6
ppm="$out/tray-after.ppm"
virsh screenshot "$vm" --file "$ppm" >/dev/null 2>&1 && command -v magick >/dev/null && magick "$ppm" "$out/tray-after.png" && rm -f "$ppm"

echo "results in $out"
if [ "$fail" = 0 ]; then echo PASS; else echo FAIL; fi
exit "$fail"
