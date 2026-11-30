#!/usr/bin/env bash
# Builds the Taco gallery for Windows, runs it in the Windows VM, reads its UI Automation tree
# and takes a screenshot.
#
#   scripts/windows-vm-gallery.sh [--keep-running]
#
# Same host and setup as scripts/windows-vm-test.sh (see scripts/windows-vm/README.md). Run it on the
# host that holds the VM. Steps:
#   1. cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-gallery (static C runtime)
#   2. start the VM if it is off, copy gallery.exe and uia-check.ps1 to C:\taco
#   3. run 1: TACO_EXIT_AFTER=30, the exit code must be 0
#   4. run 2: the window stays open; uia-check.ps1 lists the UI Automation tree, presses Save with
#      the Invoke pattern and checks that the status line changed; `virsh screenshot` takes the display
#   5. shut the VM down if this script started it
# Results go to target/windows-vm/: gallery-<time>.png, gallery-uia.txt, gallery-stderr.txt, gallery-title.txt.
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
exe="${CARGO_TARGET_DIR:-$repo/target}/x86_64-pc-windows-msvc/release/gallery.exe"
fail=0
started=0

sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no
    -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }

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
(cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-gallery --bin gallery) \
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
vmssh 'Stop-Process -Name gallery -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco | Out-Null' >/dev/null
vmscp "$exe" "taco@127.0.0.1:C:/taco/gallery.exe" || { echo "FAIL: scp"; exit 1; }
vmscp "$repo/scripts/windows-vm/uia-check.ps1" "taco@127.0.0.1:C:/taco/uia-check.ps1" || { echo "FAIL: scp ps1"; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"; finish' EXIT
cat > "$work/g1.cmd" <<'EOF'
@echo off
del C:\taco\g-stderr.txt C:\taco\g-exit1.txt 2>nul
set TACO_EXIT_AFTER=30
C:\taco\gallery.exe 2> C:\taco\g-stderr.txt
echo %errorlevel% > C:\taco\g-exit1.txt
EOF
cat > "$work/g2.cmd" <<'EOF'
@echo off
del C:\taco\g-title.txt C:\taco\g-up2.txt C:\taco\uia.txt 2>nul
start "" C:\taco\gallery.exe
timeout /t 10 /nobreak >nul
powershell -NoProfile -Command "(Get-Process gallery).MainWindowTitle | Set-Content C:\taco\g-title.txt"
powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\uia-check.ps1
echo up > C:\taco\g-up2.txt
EOF
sed -i 's/$/\r/' "$work/g1.cmd" "$work/g2.cmd"
vmscp "$work/g1.cmd" "$work/g2.cmd" "taco@127.0.0.1:C:/taco/" || { echo "FAIL: scp scripts"; exit 1; }

run_interactive() { # script marker timeout_s
    vmssh "schtasks /Create /TN taco-run /TR 'C:\\taco\\$1' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-run | Out-Null" >/dev/null 2>&1 || return 1
    for _ in $(seq 1 "$3"); do
        vmssh "if (Test-Path C:\\taco\\$2) { exit 0 } else { exit 1 }" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}

echo "== run 1 (exit after 30 frames)"
if run_interactive g1.cmd g-exit1.txt 240; then
    vmscp "taco@127.0.0.1:C:/taco/g-stderr.txt" "$out/gallery-stderr.txt" 2>/dev/null || : > "$out/gallery-stderr.txt"
    code="$(vmssh 'Get-Content C:\taco\g-exit1.txt' 2>/dev/null | tr -d '\r\n ')"
    echo "exit code: ${code:-unknown}"
    [ "${code:-1}" = "0" ] || { echo "FAIL: exit code ${code:-unknown}"; fail=1; }
else
    echo "FAIL: run 1 did not finish within 240 s"
    fail=1
fi

echo "== run 2 (window stays open, UI Automation, screenshot)"
if run_interactive g2.cmd g-up2.txt 240; then
    sleep 2
    ppm="$out/gallery-$stamp.ppm"
    virsh screenshot "$vm" --file "$ppm" >/dev/null
    png="$out/gallery-$stamp.png"
    if command -v magick >/dev/null; then magick "$ppm" "$png" && rm -f "$ppm"; else png="$ppm"; fi
    vmscp "taco@127.0.0.1:C:/taco/g-title.txt" "$out/gallery-title.txt" 2>/dev/null
    vmscp "taco@127.0.0.1:C:/taco/uia.txt" "$out/gallery-uia.txt" 2>/dev/null
    title="$(tr -d '\r' < "$out/gallery-title.txt" 2>/dev/null | head -1)"
    echo "window title: ${title:-none}"
    echo "screenshot: $png"
    case "$title" in
        *Dx12*|*Vulkan*|*Gl*) echo "wgpu backend: ok" ;;
        *) echo "FAIL: the window title does not name a wgpu backend"; fail=1 ;;
    esac
    head -1 "$out/gallery-uia.txt" | tr -d '\r'
    for want in 'Button|Run' 'Button|Save' 'StatusBar|' 'List'; do
        grep -q "$want" "$out/gallery-uia.txt" && echo "UIA tree has $want: ok" || { echo "FAIL: UIA tree lacks $want"; fail=1; }
    done
    grep -q "status line now has 'Saved (not really)': True" "$out/gallery-uia.txt" \
        && echo "Invoke on Save reached the app: ok" || { echo "FAIL: Invoke on Save did not change the status line"; fail=1; }
else
    echo "FAIL: run 2 did not finish within 240 s"
    fail=1
fi
vmssh 'Stop-Process -Name gallery -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-run /F | Out-Null' >/dev/null 2>&1

if [ "$fail" = 0 ]; then echo "PASS"; else echo "FAIL"; fi
exit "$fail"
