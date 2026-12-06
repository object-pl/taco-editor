#!/usr/bin/env bash
# Builds the Taco editor for Windows, runs it in the Windows VM in one theme at several display
# scalings and takes a screenshot at each (docs/look.md).
#
#   scripts/windows-vm-look.sh [--theme dark] [--scales "100 125 150"] [--no-build] [--keys] [--out DIR]
#
# Same host and VM as scripts/windows-vm-editor.sh (the Linux laptop, see scripts/windows-vm/README.md). The
# VM is shared: the script takes ~/winvm.lock for its whole run, leaves the VM running and sets the
# scaling back to 100% at the end. It starts and kills only its own copy of the program,
# C:\taco\look\taco-look.exe, never `taco.exe` of another run.
#
# The display of the VM is 1280 x 800 device pixels; the window covers it, so at 125% the window is
# 1024 x 640 logical pixels and at 150% 853 x 533. Each step runs scripts/windows-vm/look-shot.ps1
# in the interactive session (the display settings need one) and takes the picture inside the VM.
# --keys opens main.rs and the terminal first (Ctrl+P, Ctrl+J). Results: <out>/look-<theme>-<scale>.png.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
vm="${WINVM_NAME:-taco-win11}"
port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
theme=dark; scales="100 125 150"; build=1; keys=""; out="$repo/target/windows-vm/look"
while [ $# -gt 0 ]; do
    case "$1" in
        --theme) theme="$2"; shift ;;
        --scales) scales="$2"; shift ;;
        --no-build) build=0 ;;
        --keys) keys="-Keys" ;;
        --out) out="$2"; shift ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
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
printf '# Demo\r\n\r\nA small project.\r\n' > "$work/README.md"
printf '[package]\r\nname = "demo"\r\nversion = "0.1.0"\r\n' > "$work/Cargo.toml"
cat > "$work/main.rs" <<'EOF'
// Prints a greeting and a count.
use std::collections::HashMap;

#[derive(Debug)]
struct Greeter {
    name: String,
    times: u32,
}

impl Greeter {
    fn greet(&self) -> String {
        format!("Hello, {}! ({} times)", self.name, self.times)
    }
}

fn main() {
    let mut seen: HashMap<&str, u32> = HashMap::new();
    let g = Greeter { name: "world".to_string(), times: 3 };
    *seen.entry("world").or_insert(0) += 1;
    println!("{}", g.greet());
}
EOF
sed -i 's/$/\r/' "$work/main.rs"
printf 'theme = "%s"\r\n' "$theme" > "$work/machine.toml"
vmssh 'Remove-Item -Recurse -Force C:\taco\look -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\taco\look\project\src, C:\taco\look\config | Out-Null' >/dev/null
vmscp "$exe" "taco@127.0.0.1:C:/taco/look/taco-look.exe" || { echo "FAIL: scp exe"; exit 1; }
vmscp "$repo/scripts/windows-vm/look-shot.ps1" "$repo/scripts/windows-vm/set-dpi.ps1" "taco@127.0.0.1:C:/taco/look/" || { echo "FAIL: scp scripts"; exit 1; }
vmscp "$work/README.md" "$work/Cargo.toml" "taco@127.0.0.1:C:/taco/look/project/" || { echo "FAIL: scp project"; exit 1; }
vmscp "$work/main.rs" "taco@127.0.0.1:C:/taco/look/project/src/" || { echo "FAIL: scp project src"; exit 1; }
vmscp "$work/machine.toml" "taco@127.0.0.1:C:/taco/look/config/" || { echo "FAIL: scp config"; exit 1; }

# Runs a PowerShell command line in the interactive session and waits for the file $2.
interactive() {
    vmssh "schtasks /Create /TN taco-look /TR 'powershell -NoProfile -ExecutionPolicy Bypass $1' /SC ONCE /ST 00:00 /RU taco /IT /F | Out-Null; schtasks /Run /TN taco-look | Out-Null" >/dev/null 2>&1 || return 1
    for _ in $(seq 1 "${3:-120}"); do
        vmssh "if (Test-Path $2) { exit 0 } else { exit 1 }" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}

fail=0
# Another run on the shared VM has a window on the same display: wait until it is gone.
wait_for_quiet() {
    for _ in $(seq 1 150); do
        n="$(vmssh '@(Get-Process taco, taco-tray, text-area, taco-gallery -ErrorAction SilentlyContinue).Count' 2>/dev/null | tr -d '[:space:]')"
        [ "${n:-0}" = "0" ] && return 0
        sleep 2
    done
    echo "warning: another program of the editor is still running in the VM"
}

for scale in $scales; do
    echo "== $theme at $scale%"
    wait_for_quiet
    shot="C:\\taco\\look\\shot-$scale.png"
    if interactive "-File C:\\taco\\look\\look-shot.ps1 -Scale $scale -Out $shot $keys" "$shot.done" 150; then
        vmscp "taco@127.0.0.1:C:/taco/look/shot-$scale.png" "$out/look-$theme-$scale.png" && echo "$out/look-$theme-$scale.png"
    else
        echo "FAIL: no screenshot at $scale%"; fail=1
    fi
done
echo "== scaling back to 100%"
interactive "-File C:\\taco\\look\\set-dpi.ps1 100" "C:\\taco\\look\\set-dpi.ps1" 30 >/dev/null
sleep 8
vmssh 'Stop-Process -Name taco-look -Force -ErrorAction SilentlyContinue; schtasks /Delete /TN taco-look /F | Out-Null' >/dev/null 2>&1
[ "$fail" = 0 ] && echo PASS || echo FAIL
exit "$fail"
