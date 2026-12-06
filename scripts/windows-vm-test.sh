#!/usr/bin/env bash
# Builds the Taco text-area spike for Windows, runs it in the Windows VM and reports pass or fail.
#
#   scripts/windows-vm-test.sh [--keep-running]
#
# Needs: the VM from scripts/windows-vm-setup.sh, cargo-xwin (cargo install cargo-xwin --locked),
# the target x86_64-pc-windows-msvc, and lld-link on PATH (a symlink to rust-lld works).
# Run it on the host that holds the VM (the Linux laptop), not on a machine that reaches it over ssh.
#
# Steps:
#   1. cargo xwin build --release --target x86_64-pc-windows-msvc (the real Windows target), with a
#      static C runtime so the VM needs no Visual C++ redistributable
#   2. start the VM if it is off, wait for sshd
#   3. copy text-area.exe to C:\taco
#   4. run 1: TACO_SPIKE_TYPE=text TACO_SPIKE_EXIT_AFTER=30; the document is printed to stderr
#   5. run 2: the window stays open, the window title (it names the wgpu backend and adapter) is
#      read, `virsh screenshot` takes the VM display, the process is killed
#   6. if this script started the VM, shut it down (not delete); --keep-running or WINVM_KEEP=1 leaves it on
#
# Both runs start through a scheduled task with /IT, so the window opens on the desktop of the
# auto-logged-in user "taco" and not in the non-interactive ssh session.
# Results go to target/windows-vm/: screenshot-<time>.png, stderr.txt, title.txt.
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
exe="$repo/target/x86_64-pc-windows-msvc/release/text-area.exe"
phrase="taco-winvm-$stamp"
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

# 1. Build.
echo "== build"
(cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-spike-text --bin text-area) \
    || { echo "FAIL: build"; exit 1; }

# 2. VM.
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
# The scheduled task needs the desktop of "taco", which exists after the auto-logon.
vmssh 'while (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Sleep -Seconds 2 }' || true

# 3. Copy.
echo "== copy"
vmssh 'Stop-Process -Name text-area -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco | Out-Null' >/dev/null
vmscp "$exe" "taco@127.0.0.1:C:/taco/text-area.exe" || { echo "FAIL: scp"; exit 1; }

# The wrapper scripts are written here and copied, so no quoting has to survive ssh and cmd.
work="$(mktemp -d)"
trap 'rm -rf "$work"; finish' EXIT
cat > "$work/run1.cmd" <<EOF
@echo off
del C:\taco\stderr.txt C:\taco\exit1.txt 2>nul
set TACO_SPIKE_TYPE=$phrase
set TACO_SPIKE_EXIT_AFTER=30
C:\taco\text-area.exe 2> C:\taco\stderr.txt
echo %errorlevel% > C:\taco\exit1.txt
EOF
cat > "$work/run2.cmd" <<EOF
@echo off
del C:\taco\title.txt C:\taco\up2.txt 2>nul
set TACO_SPIKE_TYPE=$phrase
start "" C:\taco\text-area.exe
timeout /t 10 /nobreak >nul
powershell -NoProfile -Command "(Get-Process text-area).MainWindowTitle | Set-Content C:\taco\title.txt"
echo up > C:\taco\up2.txt
EOF
sed -i 's/$/\r/' "$work/run1.cmd" "$work/run2.cmd"
vmscp "$work/run1.cmd" "$work/run2.cmd" "taco@127.0.0.1:C:/taco/" || { echo "FAIL: scp scripts"; exit 1; }

# Runs a .cmd in the interactive session and waits for a marker file.
run_interactive() { # script marker timeout_s
    vmssh "schtasks /Create /TN taco-run /TR 'C:\\taco\\$1' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-run | Out-Null" >/dev/null 2>&1 || return 1
    for _ in $(seq 1 "$3"); do
        vmssh "if (Test-Path C:\\taco\\$2) { exit 0 } else { exit 1 }" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}

# 4. Run 1: type text, exit after 30 frames, document on stderr.
echo "== run 1 (type text, exit after 30 frames)"
if run_interactive run1.cmd exit1.txt 90; then
    vmscp "taco@127.0.0.1:C:/taco/stderr.txt" "$out/stderr.txt" 2>/dev/null || : > "$out/stderr.txt"
    code="$(vmssh 'Get-Content C:\taco\exit1.txt' 2>/dev/null | tr -d '\r\n ')"
    echo "exit code: ${code:-unknown}"
    if grep -q "document:.*$phrase" "$out/stderr.txt"; then
        echo "document contains the typed text: ok"
    else
        echo "FAIL: stderr has no document line with the typed text ($out/stderr.txt)"
        fail=1
    fi
    [ "${code:-1}" = "0" ] || { echo "FAIL: exit code ${code:-unknown}"; fail=1; }
else
    echo "FAIL: run 1 did not finish within 90 s"
    fail=1
fi

# 5. Run 2: window open, title, screenshot.
echo "== run 2 (window stays open, screenshot)"
if run_interactive run2.cmd up2.txt 60; then
    sleep 2
    ppm="$out/screenshot-$stamp.ppm"
    virsh screenshot "$vm" --file "$ppm" >/dev/null
    png="$out/screenshot-$stamp.png"
    if command -v magick >/dev/null; then magick "$ppm" "$png" && rm -f "$ppm"; else png="$ppm"; fi
    vmscp "taco@127.0.0.1:C:/taco/title.txt" "$out/title.txt" 2>/dev/null
    title="$(tr -d '\r' < "$out/title.txt" 2>/dev/null | head -1)"
    echo "window title: ${title:-none}"
    echo "screenshot: $png"
    case "$title" in
        *Dx12*|*Vulkan*|*Gl*) echo "wgpu backend: ok" ;;
        *) echo "FAIL: the window title does not name a wgpu backend"; fail=1 ;;
    esac
    # A black or single-colour screen means nothing was drawn.
    if command -v magick >/dev/null; then
        colours="$(magick "$png" -format %k info:)"
        echo "colours in the screenshot: $colours"
        [ "${colours:-0}" -gt 8 ] || { echo "FAIL: the screenshot is nearly one colour"; fail=1; }
    fi
else
    echo "FAIL: run 2 did not start the window within 60 s"
    fail=1
fi
vmssh 'Stop-Process -Name text-area -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-run /F | Out-Null' >/dev/null 2>&1

if [ "$fail" = 0 ]; then echo "PASS"; else echo "FAIL"; fi
exit "$fail"
