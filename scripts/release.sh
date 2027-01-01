#!/usr/bin/env bash
# Tests, then builds the Mac image and the Android package into dist/.
# The database and the keys of this Mac are never read: the tests use temporary folders.
set -euo pipefail
cd "$(dirname "$0")/.."

export JAVA_HOME="${JAVA_HOME:-/Applications/Android Studio.app/Contents/jbr/Contents/Home}"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
newest() { find "$1" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1; }
NDK_HOME="${NDK_HOME:-$(newest "$ANDROID_HOME/ndk")}"
export NDK_HOME
tools="$(newest "$ANDROID_HOME/build-tools")"
target="${CARGO_TARGET_DIR:-$(cargo metadata --no-deps --format-version 1 |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')}"
version="$(python3 -c 'import json; print(json.load(open("crates/orgzr-app/tauri.conf.json"))["version"])')"
dist="$PWD/dist"
mkdir -p "$dist"

cargo test --workspace
node --test crates/orgzr-app/tests/*.mjs

cd crates/orgzr-app
# --ci: the image is made without asking Finder to arrange its window.
cargo tauri build --ci --bundles dmg
cp "$target/release/bundle/dmg/orgzr_${version}_aarch64.dmg" "$dist/orgzr-$version.dmg"

cargo tauri android build --ci --apk --target aarch64
unsigned=gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk
apk="$dist/orgzr-$version.apk"
"$tools/zipalign" -f -P 16 4 "$unsigned" "$apk"
# The debug key and its public password: enough to install by hand, not for a store.
"$tools/apksigner" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android --v4-signing-enabled false "$apk"

"$tools/apksigner" verify "$apk"
# Not grep -q: it stops reading early, and under pipefail that can fail the whole check.
"$tools/aapt2" dump xmltree --file AndroidManifest.xml "$apk" | grep 'allowBackup.*=false' >/dev/null ||
  { echo "allowBackup is not false in $apk" >&2; exit 1; }
ls -lh "$dist"
