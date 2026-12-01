#!/usr/bin/env bash
# Builds the Taco editor for Windows, runs it in the Windows VM on a small project, drives it through
# UI Automation and takes a screenshot.
#
#   scripts/windows-vm-editor.sh [--keep-running]
#
# Same host and setup as scripts/windows-vm-gallery.sh (see scripts/windows-vm/README.md). Steps:
#   1. cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-editor (static C runtime)
#   2. start the VM if it is off, copy taco.exe, uia-editor.ps1 and the project to C:\taco
#   3. run 1: TACO_EXIT_AFTER=30, the exit code must be 0
#   4. run 2: the window stays open; uia-editor.ps1 reads the tree, opens a file, changes the file
#      and creates another from outside, uses the clipboard and starts the terminal (ConPTY);
#      `virsh screenshot` takes the display
#   5. shut the VM down if this script started it
# Results go to target/windows-vm/: editor-<time>.png, editor-uia.txt, editor-stderr.txt, editor-title.txt.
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
(cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-editor --bin taco) \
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
vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; Remove-Item -Recurse -Force C:\taco\project -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\project\src | Out-Null' >/dev/null
vmscp "$exe" "taco@127.0.0.1:C:/taco/taco.exe" || { echo "FAIL: scp"; exit 1; }
vmscp "$repo/scripts/windows-vm/uia-editor.ps1" "taco@127.0.0.1:C:/taco/uia-editor.ps1" || { echo "FAIL: scp ps1"; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"; finish' EXIT
printf '# Demo\r\n\r\nA small project.\r\n' > "$work/README.md"
printf '[package]\r\nname = "demo"\r\nversion = "0.1.0"\r\n' > "$work/Cargo.toml"
printf 'fn main() {\r\n    println!("hello");\r\n}\r\n' > "$work/main.rs"
vmscp "$work/README.md" "$work/Cargo.toml" "taco@127.0.0.1:C:/taco/project/" || { echo "FAIL: scp project"; exit 1; }
vmscp "$work/main.rs" "taco@127.0.0.1:C:/taco/project/src/" || { echo "FAIL: scp project src"; exit 1; }
cat > "$work/e1.cmd" <<'EOF'
@echo off
del C:\taco\e-stderr.txt C:\taco\e-exit1.txt 2>nul
set TACO_EXIT_AFTER=30
C:\taco\taco.exe C:\taco\project 2> C:\taco\e-stderr.txt
echo %errorlevel% > C:\taco\e-exit1.txt
EOF
cat > "$work/e2.cmd" <<'EOF'
@echo off
del C:\taco\e-title.txt C:\taco\e-up2.txt C:\taco\uia-editor.txt 2>nul
start "" C:\taco\taco.exe C:\taco\project
timeout /t 10 /nobreak >nul
powershell -NoProfile -Command "(Get-Process taco).MainWindowTitle | Set-Content C:\taco\e-title.txt"
powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\uia-editor.ps1
echo up > C:\taco\e-up2.txt
EOF
sed -i 's/$/\r/' "$work/e1.cmd" "$work/e2.cmd"
vmscp "$work/e1.cmd" "$work/e2.cmd" "taco@127.0.0.1:C:/taco/" || { echo "FAIL: scp scripts"; exit 1; }

run_interactive() { # script marker timeout_s
    vmssh "schtasks /Create /TN taco-run /TR 'C:\\taco\\$1' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-run | Out-Null" >/dev/null 2>&1 || return 1
    for _ in $(seq 1 "$3"); do
        vmssh "if (Test-Path C:\\taco\\$2) { exit 0 } else { exit 1 }" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}

echo "== run 1 (exit after 30 frames)"
if run_interactive e1.cmd e-exit1.txt 240; then
    vmscp "taco@127.0.0.1:C:/taco/e-stderr.txt" "$out/editor-stderr.txt" 2>/dev/null || : > "$out/editor-stderr.txt"
    code="$(vmssh 'Get-Content C:\taco\e-exit1.txt' 2>/dev/null | tr -d '\r\n ')"
    echo "exit code: ${code:-unknown}"
    [ "${code:-1}" = "0" ] || { echo "FAIL: exit code ${code:-unknown}"; fail=1; }
else
    echo "FAIL: run 1 did not finish within 240 s"
    fail=1
fi

echo "== run 2 (window stays open, UI Automation, screenshot)"
if run_interactive e2.cmd e-up2.txt 300; then
    sleep 2
    ppm="$out/editor-$stamp.ppm"
    virsh screenshot "$vm" --file "$ppm" >/dev/null
    png="$out/editor-$stamp.png"
    if command -v magick >/dev/null; then magick "$ppm" "$png" && rm -f "$ppm"; else png="$ppm"; fi
    vmscp "taco@127.0.0.1:C:/taco/e-title.txt" "$out/editor-title.txt" 2>/dev/null
    vmscp "taco@127.0.0.1:C:/taco/uia-editor.txt" "$out/editor-uia.txt" 2>/dev/null
    vmscp "taco@127.0.0.1:C:/taco/menu-hover.png" "$out/editor-menu-hover-$stamp.png" 2>/dev/null
    title="$(tr -d '\r' < "$out/editor-title.txt" 2>/dev/null | head -1)"
    echo "window title: ${title:-none}"
    echo "screenshot: $png"
    case "$title" in
        *Dx12*|*Vulkan*|*Gl*) echo "wgpu backend: ok" ;;
        *) echo "FAIL: the window title does not name a wgpu backend"; fail=1 ;;
    esac
    grep -h "^check:" "$out/editor-uia.txt" | tr -d '\r'
    grep -q "^check:.*: False" "$out/editor-uia.txt" && fail=1
    grep -q "^check:" "$out/editor-uia.txt" || { echo "FAIL: no checks ran"; fail=1; }
else
    echo "FAIL: run 2 did not finish within 300 s"
    fail=1
fi
vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-run /F | Out-Null' >/dev/null 2>&1

if [ "$fail" = 0 ]; then echo "PASS"; else echo "FAIL"; fi
exit "$fail"
