#!/usr/bin/env bash
# Puts a project folder where the Taco editor on Android can read it.
#
#   scripts/android-push.sh <local-folder> [name]
#
# The folder lands in /sdcard/Android/data/pl.taco.editor/files/<name> (default: workspace, the
# folder the app opens on its own). Start the app once first, so Android has made the app's
# folder. adb creates folders owned by the shell user with mode 770, and the app gets
# "permission denied" on them, so the script ends with chmod -R a+rwX. To open another folder than
# `workspace`, start the app with the intent extra `folder` (it is read at a fresh start):
#
#   adb shell am start -S -n pl.taco.editor/.MainActivity --es folder /sdcard/Android/data/pl.taco.editor/files/<name>
set -euo pipefail

src="${1:?usage: android-push.sh <local-folder> [name]}"
name="${2:-workspace}"
dest="/sdcard/Android/data/pl.taco.editor/files/$name"

adb shell "mkdir -p '$dest'"
adb push "$src/." "$dest/"
# The app's own folder refuses a chmod from the shell user; what is inside it takes one.
adb shell "chmod -R a+rwX '$dest'" || true
echo "pushed $src to $dest"
