#!/usr/bin/env bash
# Align and sign the APK that `cargo tauri android build` produces.
#
# Usage: scripts/sign-android-apk.sh <unsigned.apk> <signed.apk>
#
# The Gradle project is generated on every run and has no signing config, so its release APK comes out unsigned, and Android refuses to install an unsigned package (#8916).
#
# Environment:
#   ANDROID_BUILD_TOOLS        directory with zipalign and apksigner
#   ANDROID_KEYSTORE_PATH      keystore file
#   ANDROID_KEYSTORE_PASSWORD  keystore password
#   ANDROID_KEY_ALIAS          alias of the release key
#   ANDROID_KEY_PASSWORD       password of the release key
set -euo pipefail

if [ $# -ne 2 ]; then
  echo "usage: $0 <unsigned.apk> <signed.apk>" >&2
  exit 2
fi
in=$1
out=$2
: "${ANDROID_BUILD_TOOLS:?}" "${ANDROID_KEYSTORE_PATH:?}" "${ANDROID_KEYSTORE_PASSWORD:?}" "${ANDROID_KEY_ALIAS:?}" "${ANDROID_KEY_PASSWORD:?}"

aligned=$(mktemp "${TMPDIR:-/tmp}/aligned.XXXXXX.apk")
trap 'rm -f "$aligned"' EXIT

# Alignment has to come first: changing the file afterwards would invalidate the signature.
"$ANDROID_BUILD_TOOLS/zipalign" -f -p 4 "$in" "$aligned"
# The passwords are read from the environment, so they never appear in the process list.
"$ANDROID_BUILD_TOOLS/apksigner" sign \
  --ks "$ANDROID_KEYSTORE_PATH" \
  --ks-pass env:ANDROID_KEYSTORE_PASSWORD \
  --ks-key-alias "$ANDROID_KEY_ALIAS" \
  --key-pass env:ANDROID_KEY_PASSWORD \
  --out "$out" \
  "$aligned"
"$ANDROID_BUILD_TOOLS/apksigner" verify --verbose --print-certs "$out"
