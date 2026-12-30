#!/usr/bin/env bash
# Runs the acceptance features against Taco on the tablet through the automation endpoint.
# Meant for the Linux laptop, which has the tablet on adb.
#
#   scripts/acceptance-android.sh [--no-build]
#
# Builds the APK with the `automation` feature, installs it, pushes the demo project, starts the
# app with the intent extras `automation` and `automation_token`, forwards the port with
# `adb forward` and runs `cargo test -p taco-acceptance` with TACO_DRIVER=remote,
# TACO_PLATFORM=android. The report (log, screenshot per scenario, trees of failures) goes to
# target/acceptance-android/<time>/. Every adb call takes `flock ~/tablet.lock`.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
port="${TACO_AUTOMATION_PORT:-7878}"
pkg=pl.taco.editor
adb() { flock "$HOME/tablet.lock" adb "$@"; }
# A non-interactive shell on the Linux laptop has neither Homebrew's gradle on PATH nor a JDK the Android
# plugin accepts (jlink of JDK 27 fails on android-35); use Homebrew's JDK 21 when it is there.
if [ -d /home/linuxbrew/.linuxbrew/opt/openjdk@21 ]; then
    export JAVA_HOME=/home/linuxbrew/.linuxbrew/opt/openjdk@21
    export PATH="$JAVA_HOME/bin:/home/linuxbrew/.linuxbrew/bin:$PATH"
fi
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}" ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}"
out="${CARGO_TARGET_DIR:-$repo/target}/acceptance-android/$(date +%Y%m%d-%H%M%S)"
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
TACO_DRIVER=remote TACO_PLATFORM=android TACO_REMOTE_ADDR="127.0.0.1:$port" TACO_REMOTE_TOKEN="$token" \
    TACO_REPORT_DIR="$out" cargo test -j4 -p taco-acceptance --test acceptance 2>&1 | tee "$out/log.txt"
code=${PIPESTATUS[0]}
echo "report: $out"
exit "$code"
