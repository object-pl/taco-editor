#!/usr/bin/env bash
# Checks File: Open folder..., the recent folders and auto save in the real Taco window in the
# Windows VM: the system folder dialog, the folder list across restarts, the files auto save writes.
#
#   scripts/windows-vm-folders.sh [--keep-running]
#
# Same host and setup as scripts/windows-vm-editor.sh (see scripts/windows-vm/README.md). Steps:
#   1. cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-editor --features automation (static C runtime)
#   2. start the VM if it is off, copy taco.exe and folders-check.ps1 to C:\taco
#   3. run the script in the interactive session: it starts and stops taco.exe itself, with
#      TACO_CONFIG_DIR=C:\taco\fold\cfg, sends keys and text through the automation endpoint, drives the dialog and reads the window through
#      UI Automation; screenshots of the dialog and the end state are taken with `virsh screenshot`
#   4. shut the VM down if this script started it
# Results go to target/windows-vm/: folders-<time>.txt (one `check:` line per check) and a screenshot.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
keep="${WINVM_KEEP:-0}"
[ "${1:-}" = "--keep-running" ] && keep=1
export LIBVIRT_DEFAULT_URI=qemu:///session
export PATH="$HOME/.cargo/bin:$PATH"

out="$repo/target/windows-vm"
mkdir -p "$out"
stamp="$(date +%Y%m%d-%H%M%S)"
exe="${CARGO_TARGET_DIR:-$repo/target}/x86_64-pc-windows-msvc/release/taco.exe"
fail=0
started=0

sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no
    -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }
shot() { # name
    ppm="$out/folders-$stamp-$1.ppm"
    virsh screenshot "$vm" --file "$ppm" >/dev/null 2>&1 && { command -v magick >/dev/null && magick "$ppm" "$out/folders-$stamp-$1.png" && rm -f "$ppm"; }
}

finish() {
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
(cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" cargo xwin build -j4 --release --target x86_64-pc-windows-msvc -p taco-editor --bin taco --features automation) \
    || { echo "FAIL: build"; exit 1; }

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
vmssh 'Get-Process taco -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item C:\taco\folders-check.txt, C:\taco\folders-run.txt -ErrorAction SilentlyContinue' >/dev/null 2>&1
vmscp "$exe" "taco@127.0.0.1:C:/taco/taco.exe" || { echo "FAIL: scp exe"; exit 1; }
vmscp "$repo/scripts/windows-vm/folders-check.ps1" "taco@127.0.0.1:C:/taco/folders-check.ps1" || { echo "FAIL: scp ps1"; exit 1; }
work="$(mktemp -d)"
trap 'rm -rf "$work"; finish' EXIT
cat > "$work/folders.cmd" <<'EOF'
@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\folders-check.ps1
echo up > C:\taco\folders-run.txt
EOF
sed -i 's/$/\r/' "$work/folders.cmd"
vmscp "$work/folders.cmd" "taco@127.0.0.1:C:/taco/folders.cmd" || { echo "FAIL: scp cmd"; exit 1; }

echo "== run (the script starts and stops taco.exe itself, about 3 minutes)"
vmssh "schtasks /Create /TN taco-folders /TR 'C:\\taco\\folders.cmd' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-folders | Out-Null" >/dev/null 2>&1 || { echo "FAIL: cannot start the task"; exit 1; }
shot_taken=0
done_run=0
for i in $(seq 1 420); do
    vmssh 'if (Test-Path C:\taco\folders-run.txt) { exit 0 } else { exit 1 }' 2>/dev/null && { done_run=1; break; }
    # One screenshot while the folder dialog is on screen.
    if [ "$shot_taken" = 0 ] && vmssh 'if ((Get-Content C:\taco\folders-check.txt -ErrorAction SilentlyContinue) -match "opens the system folder dialog") { exit 0 } else { exit 1 }' 2>/dev/null; then
        shot dialog; shot_taken=1
    fi
    sleep 1
done
shot end
if [ "$done_run" = 1 ]; then
    vmscp "taco@127.0.0.1:C:/taco/folders-check.txt" "$out/folders-$stamp.txt" || fail=1
    grep -h "^check:" "$out/folders-$stamp.txt" | tr -d '\r'
    grep -q "^check:.*: False" "$out/folders-$stamp.txt" && fail=1
    grep -q "^check:" "$out/folders-$stamp.txt" || { echo "FAIL: no checks ran"; fail=1; }
else
    echo "FAIL: the script did not finish within 7 minutes"
    fail=1
fi
vmssh 'Get-Process taco -ErrorAction SilentlyContinue | Stop-Process -Force; schtasks /Delete /TN taco-folders /F | Out-Null' >/dev/null 2>&1
echo "results: $out/folders-$stamp.txt"
if [ "$fail" = 0 ]; then echo "PASS"; else echo "FAIL"; fi
exit "$fail"
