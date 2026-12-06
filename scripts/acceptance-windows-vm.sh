#!/usr/bin/env bash
# Runs the acceptance features against Taco in the Windows VM through the automation endpoint.
# Meant for the Linux laptop (see scripts/windows-vm/README.md for the VM and its ssh key).
#
#   scripts/acceptance-windows-vm.sh [--keep-running]
#
# Cross-builds taco.exe with the `automation` feature (cargo xwin), starts the VM if it is off,
# copies the exe and the demo project, starts taco.exe in the interactive session with
# TACO_AUTOMATION on 127.0.0.1:7878 inside the VM, forwards that port to this machine over the
# ssh connection and runs `cargo test -p taco-acceptance` with TACO_DRIVER=remote. The project
# folder is in the VM, so `@files` scenarios are skipped. Report: target/acceptance-vm/<time>/.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
local_port="${TACO_AUTOMATION_PORT:-17878}"
keep=0; [ "${1:-}" = "--keep-running" ] && keep=1
export LIBVIRT_DEFAULT_URI=qemu:///session
export PATH="$HOME/.cargo/bin:$PATH"
tgt="${CARGO_TARGET_DIR:-$repo/target}"
out="$tgt/acceptance-vm/$(date +%Y%m%d-%H%M%S)"
mkdir -p "$out"
sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }
started=0
tunnel=""
finish() {
    [ -n "$tunnel" ] && kill "$tunnel" 2>/dev/null
    vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-acc /F | Out-Null' >/dev/null 2>&1
    if [ "$started" = 1 ] && [ "$keep" != 1 ]; then
        vmssh 'shutdown /s /t 0' >/dev/null 2>&1 || virsh shutdown "$vm" >/dev/null 2>&1
    fi
}
trap finish EXIT

cd "$repo"
RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" \
    cargo xwin build -j4 --release --target x86_64-pc-windows-msvc -p taco-editor --bin taco --features automation || { echo "FAIL: build"; exit 1; }
exe="$tgt/x86_64-pc-windows-msvc/release/taco.exe"

if [ "$(virsh domstate "$vm" 2>/dev/null)" != "running" ]; then
    virsh start "$vm" >/dev/null || { echo "FAIL: cannot start $vm"; exit 1; }
    started=1
fi
for _ in $(seq 1 90); do vmssh 'exit 0' 2>/dev/null && break; sleep 5; done
vmssh 'exit 0' 2>/dev/null || { echo "FAIL: no ssh to the VM"; exit 1; }
vmssh 'while (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Sleep -Seconds 2 }' || true

token="$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
seed="$(mktemp -d)/demo"
TACO_DEMO_SHELL=cmd.exe cargo run -q -p taco-acceptance --example seed -- "$seed" --fake-lsp || exit 1
vmssh 'Stop-Process -Name taco -Force -ErrorAction SilentlyContinue; Remove-Item -Recurse -Force C:\taco\acc -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\acc | Out-Null' >/dev/null
vmscp "$exe" "taco@127.0.0.1:C:/taco/taco.exe" || { echo "FAIL: scp exe"; exit 1; }
vmscp -r "$seed" "taco@127.0.0.1:C:/taco/acc/" || { echo "FAIL: scp project"; exit 1; }
cmd="$(mktemp)"
printf '@echo off\r\nset TACO_AUTOMATION=127.0.0.1:7878\r\nset TACO_AUTOMATION_TOKEN=%s\r\nstart "" %s %s\r\n' "$token" 'C:\taco\taco.exe' 'C:\taco\acc\demo' > "$cmd"
vmscp "$cmd" "taco@127.0.0.1:C:/taco/acc.cmd" || exit 1
vmssh "schtasks /Create /TN taco-acc /TR 'C:\taco\acc.cmd' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-acc | Out-Null" >/dev/null 2>&1
sleep 12
ssh "${sshopts[@]}" -N -L "127.0.0.1:$local_port:127.0.0.1:7878" taco@127.0.0.1 &
tunnel=$!
sleep 2

TACO_DRIVER=remote TACO_PLATFORM=windows TACO_REMOTE_ADDR="127.0.0.1:$local_port" TACO_REMOTE_TOKEN="$token" \
    TACO_REPORT_DIR="$out" cargo test -j4 -p taco-acceptance --test acceptance 2>&1 | tee "$out/log.txt"
code=${PIPESTATUS[0]}
virsh screenshot "$vm" --file "$out/vm-final.ppm" >/dev/null 2>&1 && command -v magick >/dev/null && magick "$out/vm-final.ppm" "$out/vm-final.png" && rm -f "$out/vm-final.ppm"
echo "report: $out"
exit "$code"
