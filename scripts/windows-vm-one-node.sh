#!/usr/bin/env bash
# Checks one node per device in the Windows VM: the editor is started with no tray running, starts
# taco-tray.exe (found next to it), connects, and its Group panel lists this device.
#
#   scripts/windows-vm-one-node.sh [--no-build] [--out DIR]
#
# Builds taco.exe, taco-tray.exe and taco-node.exe for Windows (cargo-xwin), copies them to
# C:\taco\ui, makes a group of one device in C:\taco\ui\config\node with `taco-node init`, starts the
# editor in the interactive session (steps-shot.ps1 with scripts/windows-vm/one-node-steps.txt), and
# copies back group-panel.png, the tray processes (processes.txt) and the node log (node-log.txt).
# PASS needs exactly one taco-tray process and a node log that says the node started. Same host, VM and
# lock as scripts/windows-vm-shots.sh. The data is made up.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
build=1; out="$repo/target/windows-vm/one-node"
while [ $# -gt 0 ]; do
    case "$1" in
        --out) out="$2"; shift ;;
        --no-build) build=0 ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
export LIBVIRT_DEFAULT_URI=qemu:///session
export PATH="$HOME/app2-bin:$HOME/.cargo/bin:$PATH"
mkdir -p "$out"

exec 9>"$HOME/winvm.lock"
flock 9

rel="${CARGO_TARGET_DIR:-$repo/target}/x86_64-pc-windows-msvc/release"
sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no
    -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }

if [ "$build" = 1 ]; then
    echo "== build"
    (cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" \
        cargo xwin build --release --target x86_64-pc-windows-msvc \
        -p taco-editor -p taco-tray -p taco-node-runner --bin taco --bin taco-tray --bin taco-node) || { echo "FAIL: build"; exit 1; }
fi

echo "== vm"
[ "$(virsh domstate "$vm" 2>/dev/null)" = "running" ] || virsh start "$vm" >/dev/null || { echo "FAIL: cannot start $vm"; exit 1; }
up=0
for _ in $(seq 1 90); do
    if vmssh 'exit 0' 2>/dev/null; then up=1; break; fi
    sleep 5
done
[ "$up" = 1 ] || { echo "FAIL: no ssh to the VM within 7 minutes"; exit 1; }
vmssh 'while (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Sleep -Seconds 2 }' || true

for _ in $(seq 1 150); do
    n="$(vmssh '@(Get-Process taco, taco-tray, text-area, taco-gallery -ErrorAction SilentlyContinue).Count' 2>/dev/null | tr -d '[:space:]')"
    [ "${n:-0}" = "0" ] && break
    sleep 2
done

echo "== copy"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/src"
printf '[package]\r\nname = "demo"\r\nversion = "0.1.0"\r\n' > "$work/Cargo.toml"
printf 'fn main() {}\r\n' > "$work/src/main.rs"
vmssh 'Remove-Item -Recurse -Force C:\taco\ui -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\ui\project\src, C:\taco\ui\config, C:\taco\ui\out | Out-Null' >/dev/null
vmscp "$rel/taco.exe" "taco@127.0.0.1:C:/taco/ui/taco-ui.exe" || { echo "FAIL: scp taco"; exit 1; }
vmscp "$rel/taco-tray.exe" "$rel/taco-node.exe" "taco@127.0.0.1:C:/taco/ui/" || { echo "FAIL: scp node programs"; exit 1; }
vmscp "$repo/scripts/windows-vm/steps-shot.ps1" "$repo/scripts/windows-vm/set-dpi.ps1" "$repo/scripts/windows-vm/one-node-steps.txt" "taco@127.0.0.1:C:/taco/ui/" || { echo "FAIL: scp scripts"; exit 1; }
vmscp "$work/Cargo.toml" "taco@127.0.0.1:C:/taco/ui/project/" || { echo "FAIL: scp project"; exit 1; }
vmscp "$work/src/main.rs" "taco@127.0.0.1:C:/taco/ui/project/src/" || { echo "FAIL: scp project src"; exit 1; }
vmssh 'C:\taco\ui\taco-node.exe init --group-dir C:\taco\ui\config\node --name vmdesk' || { echo "FAIL: init"; exit 1; }

interactive() {
    vmssh "schtasks /Create /TN taco-ui /TR 'powershell -NoProfile -ExecutionPolicy Bypass $1' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-ui | Out-Null" >/dev/null 2>&1 || return 1
    for _ in $(seq 1 "${3:-120}"); do
        vmssh "if (Test-Path $2) { exit 0 } else { exit 1 }" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}

fail=0
echo "== the editor starts the tray"
if interactive '-File C:\taco\ui\steps-shot.ps1 -Steps C:\taco\ui\one-node-steps.txt -OutDir C:\taco\ui\out' 'C:\taco\ui\out\done' 300; then
    vmssh 'Get-Process taco-tray | Select-Object Name, Id, Path | Format-List | Out-File -Encoding ascii C:\taco\ui\out\processes.txt; Get-Content C:\taco\ui\config\node\node.log | Out-File -Encoding ascii C:\taco\ui\out\node-log.txt; Get-Content C:\taco\ui\config\node\ipc.json | ForEach-Object { $_ -replace "secret.:.[0-9a-f]+", "secret: [REDACTED_SECRET]" } | Out-File -Encoding ascii C:\taco\ui\out\ipc-shape.txt' >/dev/null 2>&1
    for name in $(vmssh 'Get-ChildItem C:\taco\ui\out | Where-Object { $_.Extension -in ".png", ".txt" } | ForEach-Object Name' | tr -d '\r'); do
        vmscp "taco@127.0.0.1:C:/taco/ui/out/$name" "$out/$name" && echo "$out/$name"
    done
    count="$(grep -c '^Id ' "$out/processes.txt" 2>/dev/null || true)"
    [ "${count:-0}" = 1 ] || { echo "FAIL: ${count:-0} taco-tray processes (want 1)"; fail=1; }
    grep -q "the node started" "$out/node-log.txt" 2>/dev/null || { echo "FAIL: the node log does not say the node started"; fail=1; }
else
    echo "FAIL: the steps did not finish"; fail=1
fi
vmssh 'Stop-Process -Name taco-ui, taco-tray -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-ui /F | Out-Null' >/dev/null 2>&1
[ "$fail" = 0 ] && echo PASS || echo FAIL
exit "$fail"
