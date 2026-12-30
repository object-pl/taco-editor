#!/usr/bin/env bash
# Alpha criterion 6 on the tablet, by machine and without TalkBack: installs the build with the
# automation endpoint, seeds the demo project, drives the editor through the four actions and
# reads Android's view of the accessibility tree with `uiautomator dump` after each stage
# (tests/acceptance/examples/a11y_android.rs). Nothing of the device is changed except the package
# pl.taco.editor and its files; TalkBack is not switched on (the listening check is the user's, see
# docs/accessibility.md). Every adb call takes `flock ~/tablet.lock`.
#
#   scripts/a11y-android.sh [--no-build]
#
# Meant for the Linux laptop, which has the tablet on adb. Results: target/a11y-android/<time>/ with the
# dumps of each stage and result.txt.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
port="${TACO_AUTOMATION_PORT:-7878}"
pkg=pl.taco.editor
adb() { flock "$HOME/tablet.lock" adb "$@"; }
if [ -d /home/linuxbrew/.linuxbrew/opt/openjdk@21 ]; then
    export JAVA_HOME=/home/linuxbrew/.linuxbrew/opt/openjdk@21
    export PATH="$JAVA_HOME/bin:/home/linuxbrew/.linuxbrew/bin:$PATH"
fi
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}" ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}"
out="${CARGO_TARGET_DIR:-$repo/target}/a11y-android/$(date +%Y%m%d-%H%M%S)"
mkdir -p "$out"
cd "$repo"

if [ "${1:-}" != "--no-build" ]; then
    cargo ndk -t arm64-v8a -o apps/taco/android/app/src/main/jniLibs build -j4 -p taco-editor --release --features automation
    (cd apps/taco/android && gradle assembleDebug -q)
    adb install -r apps/taco/android/app/build/outputs/apk/debug/app-debug.apk
fi

token="$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
seed="$(mktemp -d)/demo"
cargo run -q -p taco-acceptance --example seed -- "$seed" --fake-lsp
adb shell am force-stop "$pkg"
adb shell "rm -rf /sdcard/Android/data/$pkg/files/workspace"
adb shell am start -n "$pkg/.MainActivity" >/dev/null
sleep 5
adb shell am force-stop "$pkg"
bash scripts/android-push.sh "$seed" workspace
adb shell am start -S -n "$pkg/.MainActivity" --es folder "/sdcard/Android/data/$pkg/files/workspace" --es automation "127.0.0.1:$port" --es automation_token "$token" >/dev/null
sleep 6
adb forward "tcp:$port" "tcp:$port"
trap 'adb forward --remove "tcp:$port" || true; adb shell am force-stop "$pkg" || true' EXIT

set +e
TACO_REMOTE_ADDR="127.0.0.1:$port" TACO_REMOTE_TOKEN="$token" TACO_SHOTS="$out" \
    cargo run -q -j4 -p taco-acceptance --example a11y_android 2>&1 | tee "$out/log.txt"
code=${PIPESTATUS[0]}
echo "report: $out"
exit "$code"
