#!/usr/bin/env bash
# Builds taco-tray for Windows, runs it in the Windows VM as a tray process, opens its menu
# (screenshots) and has it bid for a task announced from this Linux host.
#
#   scripts/windows-vm-tray.sh [--keep-running]
#
# Same host and VM as scripts/windows-vm-editor.sh (see scripts/windows-vm/README.md). Steps:
#   1. cargo xwin build --release -p taco-tray (static C runtime) and the Linux taco-node
#   2. start the VM, copy taco-tray.exe and taco-node.exe to C:\taco, open the firewall for them
#   3. a group of two: the VM's device is created in the VM, enrolled here, group.state copied back
#   4. the VM's UDP port 2224 is forwarded to 127.0.0.1:2224 of this host (QEMU monitor), the VM
#      reaches this host as 10.0.2.2
#   5. the tray starts (scheduled task, interactive session); uia-tray.ps1 finds its icon and opens
#      the menu while the screenshot is taken
#   6. this host starts a node that announces `git --version` as a build task and excludes builds
#      for itself, so the VM is the only bidder; the "why here" record and the VM's log are kept
# Results go to target/windows-vm/ (or $CARGO_TARGET_DIR/windows-vm): tray-*.png, tray-menu-*.png,
# tray-node.log, tray-announce.txt.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
keep="${WINVM_KEEP:-0}"
[ "${1:-}" = "--keep-running" ] && keep=1
export LIBVIRT_DEFAULT_URI=qemu:///session
export PATH="$HOME/.cargo/bin:$PATH"

target="${CARGO_TARGET_DIR:-$repo/target}"
out="$target/windows-vm"
mkdir -p "$out"
stamp="$(date +%Y%m%d-%H%M%S)"
win="$target/x86_64-pc-windows-msvc/release"
# HOST_NODE: an existing Linux taco-node, to skip the host build (and its disk use).
host_node="${HOST_NODE:-$target/debug/taco-node}"
host_port=2230
vm_port=2224
fail=0
started=0
pids=()

sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no
    -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }

work="$(mktemp -d)"
finish() {
    for p in "${pids[@]}"; do kill "$p" 2>/dev/null; done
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

echo "== build"
(cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" \
    cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-tray -p taco-node-runner --bin taco-tray --bin taco-node) \
    || { echo "FAIL: windows build"; exit 1; }
if [ -z "${HOST_NODE:-}" ]; then
    (cd "$repo" && cargo build -p taco-node-runner --bin taco-node) || { echo "FAIL: host build"; exit 1; }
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

echo "== copy"
vmssh 'Stop-Process -Name taco-tray -Force -ErrorAction SilentlyContinue; Remove-Item -Recurse -Force C:\taco\node -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\node | Out-Null' >/dev/null
vmscp "$win/taco-tray.exe" "$win/taco-node.exe" "taco@127.0.0.1:C:/taco/" || { echo "FAIL: scp"; exit 1; }
vmscp "$repo/scripts/windows-vm/uia-tray.ps1" "taco@127.0.0.1:C:/taco/uia-tray.ps1" || { echo "FAIL: scp ps1"; exit 1; }
vmssh 'netsh advfirewall firewall delete rule name=taco-tray | Out-Null; netsh advfirewall firewall add rule name=taco-tray dir=in action=allow protocol=UDP localport=2224 | Out-Null' >/dev/null 2>&1

# The node needs git on the PATH to fetch snapshots. MINGIT_ZIP names a MinGit zip to install in the VM.
if [ -n "${MINGIT_ZIP:-}" ]; then
    vmscp "$MINGIT_ZIP" "taco@127.0.0.1:C:/taco/mingit.zip" || { echo "FAIL: scp mingit"; exit 1; }
    vmssh 'Remove-Item -Recurse -Force C:\taco\mingit -ErrorAction SilentlyContinue; Expand-Archive C:\taco\mingit.zip C:\taco\mingit -Force; $p=[Environment]::GetEnvironmentVariable("Path","Machine"); if ($p -notlike "*C:\taco\mingit\cmd*") { [Environment]::SetEnvironmentVariable("Path", "$p;C:\taco\mingit\cmd", "Machine") }' >/dev/null 2>&1
fi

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
vmscp "$work/peers.txt" "taco@127.0.0.1:C:/taco/node/peers.txt" || { echo "FAIL: scp peers"; exit 1; }
virsh qemu-monitor-command "$vm" --hmp "hostfwd_remove hn0 udp:127.0.0.1:$vm_port" >/dev/null 2>&1
virsh qemu-monitor-command "$vm" --hmp "hostfwd_add hn0 udp:127.0.0.1:$vm_port-:$vm_port" || { echo "FAIL: hostfwd"; exit 1; }

echo "== tray"
# The task starts the tray directly (a .cmd wrapper would leave a console window on the screen).
tray_cmd="C:\taco\taco-tray.exe run --group-dir C:\taco\node --name vm --relay none --bind 0.0.0.0:$vm_port --form-factor desktop"
vmssh "schtasks /Create /TN taco-tray /TR '$tray_cmd' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-tray | Out-Null" >/dev/null 2>&1
for _ in $(seq 1 60); do
    vmssh 'if (Test-Path C:\taco\node\node.log) { exit 0 } else { exit 1 }' 2>/dev/null && break
    sleep 1
done
vmssh 'Get-Process taco-tray | Select-Object -ExpandProperty MainWindowTitle' >/dev/null 2>&1
if vmssh 'if (Get-Process taco-tray -ErrorAction SilentlyContinue) { exit 0 } else { exit 1 }' 2>/dev/null; then
    echo "taco-tray is running in the VM"
else
    echo "FAIL: taco-tray is not running"; fail=1
fi

echo "== announce from this host, then the menu while the task runs"
# The host excludes tests, so the VM is the only bidder. The task is a ping that lasts a minute: the
# menu is opened while it runs, with its "why here" line. The snapshot is served over plain HTTP from
# a bare copy by python (git daemon is not installed everywhere); a server that serves no bare commit
# ids makes the node fetch every branch.
printf '[[exclude]]\nkind = "test"\n' > "$group/machine.toml"
repo_copy="$work/demo"; mkdir -p "$repo_copy"; (cd "$repo_copy" && git init -q && echo hi > f.txt && git add . \
    && git -c user.name=t -c user.email=t@example.com commit -q -m one)
mkdir -p "$work/srv"
git clone -q --bare "$repo_copy" "$work/srv/demo.git" && git -C "$work/srv/demo.git" update-server-info
python3 -m http.server 9419 --bind 127.0.0.1 --directory "$work/srv" > "$work/http.log" 2>&1 &
pids+=($!)
head="$(git -C "$repo_copy" rev-parse HEAD)"
"$host_node" run --group-dir "$group" --name host --relay none --bind "0.0.0.0:$host_port" \
    --form-factor desktop --repo "$repo_copy" --project demo --kind test --expect 2 --snapshot "$head" \
    --remote http://10.0.2.2:9419/demo.git --announce "ping -n 60 127.0.0.1" --exit-when-done \
    > "$out/tray-announce.txt" 2>&1 &
host_pid=$!
pids+=($host_pid)
for _ in $(seq 1 60); do
    vmssh 'if (Select-String -Path C:\taco\node\node.log -Pattern "running task" -Quiet) { exit 0 } else { exit 1 }' 2>/dev/null && break
    sleep 1
done
sleep 3

shot() { # name
    ppm="$out/$1-$stamp.ppm"
    virsh screenshot "$vm" --file "$ppm" >/dev/null
    if command -v magick >/dev/null; then magick "$ppm" "$out/$1-$stamp.png" && rm -f "$ppm"; fi
}
# uia-tray.ps1 must run in the interactive session to see the notification area: a scheduled task.
printf '%s
' '@echo off' 'powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\uia-tray.ps1' > "$work/uia-tray.cmd"
vmscp "$work/uia-tray.cmd" "taco@127.0.0.1:C:/taco/uia-tray.cmd" || { echo "FAIL: scp uia-tray.cmd"; exit 1; }
vmssh 'Remove-Item C:\taco\uia-tray.txt -ErrorAction SilentlyContinue' >/dev/null 2>&1
shot tray-before
vmssh "schtasks /Create /TN taco-uia /TR 'C:\taco\uia-tray.cmd' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-uia | Out-Null" >/dev/null 2>&1
for _ in $(seq 1 30); do
    vmssh 'if (Test-Path C:\taco\uia-tray.txt) { exit 0 } else { exit 1 }' 2>/dev/null && break
    sleep 1
done
sleep 6
shot tray-menu
rm -f "$out/tray-uia.txt"; vmscp "taco@127.0.0.1:C:/taco/uia-tray.txt" "$out/tray-uia.txt" 2>/dev/null
vmssh 'schtasks /Delete /TN taco-uia /F | Out-Null' >/dev/null 2>&1

echo "== wait for the task"
wait "$host_pid"
echo "announce exit: $?"
grep -E "chosen|dropped out|ran on|exit code" "$out/tray-announce.txt" | head -10
vmscp "taco@127.0.0.1:C:/taco/node/node.log" "$out/tray-node.log" 2>/dev/null
grep -E "running|finished" "$out/tray-node.log" | tail -4

echo "results in $out"
exit "$fail"
