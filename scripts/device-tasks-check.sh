#!/usr/bin/env bash
# Alpha criterion 3 on the tablet: `cargo test` of a fake crate runs on a node of the group, the
# output streams back, Ctrl+C on the long test stops it, and the failed test is listed with its
# line. Meant for the Linux laptop, which has the tablet on adb and is the node.
#
#   scripts/device-tasks-check.sh [--no-build]
#
# Everything lives in $WORK (default ~/tasks-taco/devcheck). Fake data only. Steps:
#   1. APK with the `automation` feature (cargo ndk, gradle) and `taco-node` for this host
#   2. a group of two (this host and the tablet), the tablet's identity and node folders
#   3. a bare repository behind git http-backend on 127.0.0.1, reached by the tablet through
#      `adb reverse`; a project with a failing and a long test, pushed to the tablet
#   4. `taco-node run` here; the app started with the `config` and `automation` extras
#   5. the `device_tasks` example of taco-acceptance drives the app and takes screenshots
# Every adb call takes `flock ~/tablet.lock`. Only the package pl.taco.editor is touched.
# HOST_IP (the LAN address of this host as the tablet reaches it) comes from the environment or scripts/devices.local.env.
set -uo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
work="${WORK:-$HOME/tasks-taco/devcheck}"
target="${CARGO_TARGET_DIR:-$repo/target}"
pkg=pl.taco.editor
cfg=/sdcard/Android/data/$pkg/files/cfg
aport=7878
rport=8321
nport=2240
. "$repo/scripts/lib/devices.sh"
devices_require HOST_IP || exit 1
host_ip="$HOST_IP"
adb() { flock "$HOME/tablet.lock" adb "$@"; }
export PATH="$HOME/.cargo/bin:$PATH"
if [ -d /home/linuxbrew/.linuxbrew/opt/openjdk@21 ]; then
    export JAVA_HOME=/home/linuxbrew/.linuxbrew/opt/openjdk@21
    export PATH="$JAVA_HOME/bin:/home/linuxbrew/.linuxbrew/bin:$PATH"
fi
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}" ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}"
export PKG_CONFIG_PATH="${PKG_CONFIG_PATH:-$HOME/fc-prefix/pkgconfig}"
pids=()
cleanup() {
    for p in "${pids[@]}"; do kill "$p" 2>/dev/null; done
    adb forward --remove "tcp:$aport" >/dev/null 2>&1
    adb reverse --remove "tcp:$rport" >/dev/null 2>&1
    adb shell am force-stop "$pkg" >/dev/null 2>&1
}
trap cleanup EXIT

mkdir -p "$work" && cd "$repo" || exit 1
if [ "${1:-}" != "--no-build" ]; then
    cargo ndk -t arm64-v8a -o apps/taco/android/app/src/main/jniLibs build -j4 -p taco-editor --release --features automation || exit 1
    (cd apps/taco/android && gradle assembleDebug -q) || exit 1
    adb install -r apps/taco/android/app/build/outputs/apk/debug/app-debug.apk || exit 1
    cargo build -j4 -p taco-node-runner --bin taco-node || exit 1
fi
node="$target/debug/taco-node"

echo "== group"
rm -rf "$work/laptop" "$work/tablet" "$work/proj" "$work/remote"
"$node" init --group-dir "$work/laptop" --name laptop --recovery-code-file "$work/laptop.code" >/dev/null || exit 1
tablet_id="$("$node" device --group-dir "$work/tablet" | awk '{print $3}')"
"$node" enroll --group-dir "$work/laptop" --device "$tablet_id" --name tablet >/dev/null || exit 1
cp "$work/laptop/group.state" "$work/tablet/group.state"
laptop_id="$("$node" id --group-dir "$work/laptop")"

echo "== project and remote"
mkdir -p "$work/proj/src" "$work/remote"
cat > "$work/proj/Cargo.toml" <<'EOF'
[package]
name = "demo"
version = "0.1.0"
edition = "2021"
EOF
cat > "$work/proj/src/lib.rs" <<'EOF'
pub fn add(a: u32, b: u32) -> u32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(2, 2), 4);
    }

    #[test]
    fn fails_on_purpose() {
        assert_eq!(add(2, 2), 5, "two and two");
    }

    #[test]
    fn waits_for_ctrl_c() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}
EOF
g() { git -C "$work/proj" -c user.name=Demo -c user.email=demo@example.invalid -c commit.gpgsign=false "$@"; }
g init -q -b main && g add . && g commit -q -m seed
git init -q --bare --initial-branch=main "$work/remote/repo.git"
git -C "$work/remote/repo.git" config http.receivepack true
python3 "$repo/crates/taco-session/tests/support/http_backend.py" "$work/remote" > "$work/http.port" 2>"$work/http.err" &
pids+=($!)
sleep 2
hport="$(head -1 "$work/http.port")"
g push -q "http://127.0.0.1:$hport/repo.git" main || exit 1
adb reverse "tcp:$rport" "tcp:$hport"

echo "== tablet folders"
adb shell am force-stop "$pkg"
adb shell "rm -rf /sdcard/Android/data/$pkg/files/workspace /sdcard/Android/data/$pkg/files/cfg"
adb shell am start -n "$pkg/.MainActivity" >/dev/null; sleep 5; adb shell am force-stop "$pkg"
bash scripts/android-push.sh "$work/proj" workspace
mkdir -p "$work/cfg/identity" "$work/cfg/node"
cp "$work/tablet/device.key" "$work/tablet/group.state" "$work/cfg/identity/"
cp "$work/tablet/device.key" "$work/tablet/group.state" "$work/cfg/node/"
echo "$laptop_id addr=$host_ip:$nport" > "$work/cfg/node/peers.txt"
printf '[lsp]\nrust = "off"\n[session]\nremote = "http://127.0.0.1:%s/repo.git"\n' "$rport" > "$work/cfg/machine.toml"
adb shell "mkdir -p $cfg"
adb push "$work/cfg/." "$cfg/" >/dev/null
adb shell "chmod -R a+rwX $cfg" || true

echo "== node here"
"$node" run --group-dir "$work/laptop" --name laptop --bind "0.0.0.0:$nport" --relay none --form-factor laptop \
    --project-remote "workspace=http://127.0.0.1:$hport/repo.git" \
    > "$work/laptop-node.log" 2>&1 &
pids+=($!)
sleep 3

echo "== app"
token="$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
adb shell am start -S -n "$pkg/.MainActivity" --es config "$cfg" --es automation "127.0.0.1:$aport" --es automation_token "$token" >/dev/null
sleep 8
adb forward "tcp:$aport" "tcp:$aport"
# The tablet's node wrote its address; this node needs it to send output back.
tablet_addr="$(adb shell "cat $cfg/node/self.addr" 2>/dev/null | tr -d '\r' | head -1)"
echo "tablet node: ${tablet_addr:-unknown}"
if [ -n "$tablet_addr" ]; then
    addr_part="$(echo "$tablet_addr" | sed 's/^[^ ]* //')"
    echo "$tablet_id $addr_part" > "$work/laptop/peers.txt"
fi
sleep 5

echo "== drive"
out="$work/shots"
rm -rf "$out"; mkdir -p "$out"
TACO_REMOTE_ADDR="127.0.0.1:$aport" TACO_REMOTE_TOKEN="$token" TACO_SHOTS="$out" \
    cargo run -q -p taco-acceptance --example device_tasks 2>&1 | tee "$out/log.txt"
code=${PIPESTATUS[0]}
cp "$work/laptop-node.log" "$out/laptop-node.log"
echo "report: $out (exit $code)"
exit "$code"
