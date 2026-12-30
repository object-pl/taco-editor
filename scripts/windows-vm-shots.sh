#!/usr/bin/env bash
# Builds the Taco editor for Windows, starts it in the Windows VM and plays a file of steps (keys,
# text, pointer moves, clicks, drags) with screenshots where the steps say so
# (scripts/windows-vm/steps-shot.ps1 describes the steps).
#
#   scripts/windows-vm-shots.sh --steps steps.txt [--theme dark] [--scale 100] [--no-build] [--out DIR]
#
# Same host, VM and lock as scripts/windows-vm-look.sh (the Linux laptop, scripts/windows-vm/README.md): the
# script holds ~/winvm.lock for the whole run, waits while another Taco program runs in the VM,
# starts and kills only its own copy, C:\taco\ui\taco-ui.exe, and sets the scaling back to 100%.
# The project it opens is made up here (fake data). Results: <out>/<name>.png for each `shot`.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
steps=""; theme=dark; scale=100; build=1; out="$repo/target/windows-vm/shots"; machine=""
while [ $# -gt 0 ]; do
    case "$1" in
        --steps) steps="$2"; shift ;;
        --theme) theme="$2"; shift ;;
        --scale) scale="$2"; shift ;;
        --out) out="$2"; shift ;;
        --machine) machine="$2"; shift ;;
        --no-build) build=0 ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
[ -f "$steps" ] || { echo "give --steps FILE" >&2; exit 2; }
export LIBVIRT_DEFAULT_URI=qemu:///session
export PATH="$HOME/app2-bin:$HOME/.cargo/bin:$PATH"
mkdir -p "$out"

exec 9>"$HOME/winvm.lock"
flock 9

exe="${CARGO_TARGET_DIR:-$repo/target}/x86_64-pc-windows-msvc/release/taco.exe"
sshopts=(-i "$key" -p "$port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no
    -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
vmssh() { ssh "${sshopts[@]}" taco@127.0.0.1 "$@"; }
vmscp() { scp -q -i "$key" -P "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }

if [ "$build" = 1 ]; then
    echo "== build"
    (cd "$repo" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C link-arg=/IGNORE:4099" \
        cargo xwin build --release --target x86_64-pc-windows-msvc -p taco-editor --bin taco) || { echo "FAIL: build"; exit 1; }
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

echo "== copy"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/src" "$work/docs"
printf '# Demo\n\nA small project that says hello.\n' > "$work/README.md"
printf '[package]\nname = "demo"\nversion = "0.1.0"\n' > "$work/Cargo.toml"
printf 'pub fn hello(name: &str) -> String {\n    format!("hello, {name}")\n}\n' > "$work/src/lib.rs"
printf 'fn main() {\n    println!("{}", demo::hello("world"));\n    // hello again\n}\n' > "$work/src/main.rs"
printf 'pub fn greeting() -> &'"'"'static str {\n    "hello"\n}\n' > "$work/src/greeting.rs"
printf '# Notes\n\nSay hello first, then ask.\n' > "$work/docs/notes.md"
if [ -n "$machine" ]; then cp "$machine" "$work/machine.toml"; else printf 'theme = "%s"\n' "$theme" > "$work/machine.toml"; fi
sed -i 's/$/\r/' "$work"/README.md "$work"/Cargo.toml "$work"/src/*.rs "$work"/docs/*.md "$work"/machine.toml
vmssh 'Remove-Item -Recurse -Force C:\taco\ui -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\ui\project\src, C:\taco\ui\project\docs, C:\taco\ui\config, C:\taco\ui\out | Out-Null' >/dev/null
vmscp "$exe" "taco@127.0.0.1:C:/taco/ui/taco-ui.exe" || { echo "FAIL: scp exe"; exit 1; }
vmscp "$repo/scripts/windows-vm/steps-shot.ps1" "$repo/scripts/windows-vm/set-dpi.ps1" "$steps" "taco@127.0.0.1:C:/taco/ui/" || { echo "FAIL: scp scripts"; exit 1; }
vmscp "$work/README.md" "$work/Cargo.toml" "taco@127.0.0.1:C:/taco/ui/project/" || { echo "FAIL: scp project"; exit 1; }
vmscp "$work"/src/*.rs "taco@127.0.0.1:C:/taco/ui/project/src/" || { echo "FAIL: scp project src"; exit 1; }
vmscp "$work"/docs/*.md "taco@127.0.0.1:C:/taco/ui/project/docs/" || { echo "FAIL: scp project docs"; exit 1; }
vmscp "$work/machine.toml" "taco@127.0.0.1:C:/taco/ui/config/" || { echo "FAIL: scp config"; exit 1; }

interactive() {
    vmssh "schtasks /Create /TN taco-ui /TR 'powershell -NoProfile -ExecutionPolicy Bypass $1' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-ui | Out-Null" >/dev/null 2>&1 || return 1
    for _ in $(seq 1 "${3:-120}"); do
        vmssh "if (Test-Path $2) { exit 0 } else { exit 1 }" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}

for _ in $(seq 1 150); do
    n="$(vmssh '@(Get-Process taco, taco-tray, text-area, taco-gallery -ErrorAction SilentlyContinue).Count' 2>/dev/null | tr -d '[:space:]')"
    [ "${n:-0}" = "0" ] && break
    sleep 2
done

fail=0
echo "== steps at $scale%"
stepsname="$(basename "$steps")"
if interactive '-File C:\taco\ui\steps-shot.ps1 -Steps C:\taco\ui\'"$stepsname"' -OutDir C:\taco\ui\out -Scale '"$scale" 'C:\taco\ui\out\done' 300; then
    for name in $(vmssh 'Get-ChildItem C:\taco\ui\out | Where-Object { $_.Extension -in ".png", ".txt" } | ForEach-Object Name' | tr -d '\r'); do
        vmscp "taco@127.0.0.1:C:/taco/ui/out/$name" "$out/$name" && echo "$out/$name"
    done
else
    echo "FAIL: the steps did not finish"; fail=1
fi
if [ "$scale" != 100 ]; then
    interactive "-File C:\taco\ui\set-dpi.ps1 100" "C:\taco\ui\set-dpi.ps1" 30 >/dev/null
    sleep 8
fi
vmssh 'Stop-Process -Name taco-ui -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-ui /F | Out-Null' >/dev/null 2>&1
[ "$fail" = 0 ] && echo PASS || echo FAIL
exit "$fail"
