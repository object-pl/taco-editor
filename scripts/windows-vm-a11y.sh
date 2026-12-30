#!/usr/bin/env bash
# Alpha criterion 6 on Windows, by machine: runs the editor in the Windows VM on the demo project
# (with the scripted language server) and checks it through UI Automation, the layer NVDA and
# Narrator read (scripts/windows-vm/uia-a11y.ps1). If NVDA is installed in the VM (see
# docs/accessibility.md, "NVDA in the VM") the same flow is run with NVDA and its log is kept.
#
#   scripts/windows-vm-a11y.sh [--no-build] [--keep-running] [--nvda] [--no-uia]
#
# Meant for the Linux laptop (see scripts/windows-vm/README.md for the VM and its ssh key). The editor
# is built like for scripts/acceptance-windows-vm.sh (cargo xwin, static C runtime, the
# `automation` feature, which carries the scripted server). Results: target/a11y-vm/<time>/.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
build=1; keep=0; nvda=0; uia=1
for a in "$@"; do
    case "$a" in
        --no-build) build=0 ;;
        --keep-running) keep=1 ;;
        --nvda) nvda=1 ;;
        --no-uia) uia=0 ;;
    esac
done
export LIBVIRT_DEFAULT_URI=qemu:///session
export PATH="$HOME/app2-bin:$HOME/.cargo/bin:$PATH"
tgt="${CARGO_TARGET_DIR:-$repo/target}"
out="$tgt/a11y-vm/$(date +%Y%m%d-%H%M%S)"
mkdir -p "$out"
sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }
started=0
finish() {
    vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; Stop-Process -Name nvda -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-a11y /F | Out-Null' >/dev/null 2>&1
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

cd "$repo"
exe="$tgt/x86_64-pc-windows-msvc/release/taco.exe"
if [ "$build" = 1 ]; then
    RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" \
        cargo xwin build -j4 --release --target x86_64-pc-windows-msvc -p taco-editor --bin taco --features automation \
        || { echo "FAIL: build"; exit 1; }
fi
[ -f "$exe" ] || { echo "FAIL: no $exe"; exit 1; }

if [ "$(virsh domstate "$vm" 2>/dev/null)" != "running" ]; then
    virsh start "$vm" >/dev/null || { echo "FAIL: cannot start $vm"; exit 1; }
    started=1
fi
for _ in $(seq 1 90); do vmssh 'exit 0' 2>/dev/null && break; sleep 5; done
vmssh 'exit 0' 2>/dev/null || { echo "FAIL: no ssh to the VM"; exit 1; }
vmssh 'while (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Sleep -Seconds 2 }' || true

seed="$(mktemp -d)/demo"
TACO_DEMO_SHELL=cmd.exe cargo run -q -p taco-acceptance --example seed -- "$seed" --fake-lsp || exit 1
# SEED_CRLF=1: the sources of the demo project get CRLF line ends (what NVDA says at a line end).
[ "${SEED_CRLF:-0}" = 1 ] && find "$seed/src" -name "*.rs" -exec sed -i 's/$/\r/' {} +
vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; Remove-Item -Recurse -Force C:\taco\acc -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\acc | Out-Null' >/dev/null
vmscp "$exe" "taco@127.0.0.1:C:/taco/taco.exe" || { echo "FAIL: scp exe"; exit 1; }
vmscp -r "$seed" "taco@127.0.0.1:C:/taco/acc/" || { echo "FAIL: scp project"; exit 1; }
vmscp "$repo/scripts/windows-vm/uia-a11y.ps1" "taco@127.0.0.1:C:/taco/uia-a11y.ps1" || { echo "FAIL: scp ps1"; exit 1; }
[ -f "$repo/scripts/windows-vm/nvda-a11y.ps1" ] && vmscp "$repo/scripts/windows-vm/nvda-a11y.ps1" "taco@127.0.0.1:C:/taco/nvda-a11y.ps1"

run_interactive() { # script marker timeout_s
    vmssh "Remove-Item C:\\taco\\$2 -ErrorAction SilentlyContinue; schtasks /Create /TN taco-a11y /TR 'C:\\taco\\$1' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-a11y | Out-Null" >/dev/null 2>&1 || return 1
    for _ in $(seq 1 "$3"); do
        vmssh "if (Test-Path C:\\taco\\$2) { exit 0 } else { exit 1 }" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}

work="$(mktemp -d)"
cat > "$work/a11y.cmd" <<'EOF'
@echo off
del C:\taco\a11y-done.txt 2>nul
start "" C:\taco\taco.exe C:\taco\acc\demo
timeout /t 12 /nobreak >nul
powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\uia-a11y.ps1
echo done > C:\taco\a11y-done.txt
EOF
sed -i 's/$/\r/' "$work/a11y.cmd"
vmscp "$work/a11y.cmd" "taco@127.0.0.1:C:/taco/a11y.cmd" || exit 1

echo "== UI Automation"
fail=0
if [ "$uia" = 0 ]; then
    echo "skipped (--no-uia)"
elif run_interactive a11y.cmd a11y-done.txt 400; then
    sleep 1
    ppm="$out/vm-final.ppm"
    virsh screenshot "$vm" --file "$ppm" >/dev/null 2>&1 && command -v magick >/dev/null && magick "$ppm" "$out/vm-final.png" && rm -f "$ppm"
    vmscp "taco@127.0.0.1:C:/taco/uia-a11y.txt" "$out/uia-a11y.txt" 2>/dev/null
    vmscp "taco@127.0.0.1:C:/taco/uia-a11y-tree.txt" "$out/uia-a11y-tree.txt" 2>/dev/null
    tr -d '\r' < "$out/uia-a11y.txt" > "$out/uia-a11y.unix.txt" && mv "$out/uia-a11y.unix.txt" "$out/uia-a11y.txt"
    grep -h "^check:" "$out/uia-a11y.txt"
    grep -q "^check:.*: False" "$out/uia-a11y.txt" && fail=1
    grep -q "^check:" "$out/uia-a11y.txt" || { echo "FAIL: no checks ran"; fail=1; }
else
    echo "FAIL: the UI Automation run did not finish in 400 s"
    fail=1
fi
vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue' >/dev/null 2>&1

if [ "$nvda" = 1 ]; then
    echo "== NVDA"
    cat > "$work/nvda.cmd" <<'EOF'
@echo off
del C:\taco\nvda-done.txt 2>nul
powershell -NoProfile -ExecutionPolicy Bypass -File C:\taco\nvda-a11y.ps1
echo done > C:\taco\nvda-done.txt
EOF
    sed -i 's/$/\r/' "$work/nvda.cmd"
    vmscp "$work/nvda.cmd" "taco@127.0.0.1:C:/taco/nvda.cmd" || exit 1
    vmssh 'Remove-Item -Recurse -Force C:\taco\acc2 -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\acc2 | Out-Null' >/dev/null
    vmscp -r "$seed" "taco@127.0.0.1:C:/taco/acc2/" || exit 1
    if run_interactive nvda.cmd nvda-done.txt 600; then
        for f in nvda-run.txt nvda-speech.txt nvda.log; do vmscp "taco@127.0.0.1:C:/taco/$f" "$out/$f" 2>/dev/null; done
        tr -d '\r' < "$out/nvda-run.txt" 2>/dev/null | tail -40
    else
        echo "NVDA run did not finish in 600 s"
    fi
fi

echo "report: $out"
if [ "$fail" = 0 ]; then echo "PASS"; else echo "FAIL"; fi
exit "$fail"
