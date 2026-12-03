#!/bin/sh
# ci/android-build.sh
#
# Builds the tarball for OpenCPN on Android (arm64). Needs the Android NDK
# (ANDROID_NDK_HOME, or the newest one under the SDK), the Rust target
# aarch64-linux-android, and a checkout of OCPNAndroidCommon
# (OCPN_ANDROID_COMMON; fetched next to the build directory if not given).
set -eu
cd "$(dirname "$0")/.."

sdk=${ANDROID_HOME:-$HOME/Android/Sdk}
ndk=${ANDROID_NDK_HOME:-}
for candidate in "$ndk" $(ls -d "$sdk"/ndk/* "$HOME"/Library/Android/sdk/ndk/* 2>/dev/null | sort -r); do
  ndk=$candidate
  [ -f "$ndk/build/cmake/android.toolchain.cmake" ] && break
done
[ -f "$ndk/build/cmake/android.toolchain.cmake" ] || { echo "no Android NDK found" >&2; exit 1; }
common=${OCPN_ANDROID_COMMON:-$PWD/build-android-common}
if [ ! -d "$common/wxWidgets" ]; then
  git clone --depth 1 https://github.com/bdbcat/OCPNAndroidCommon "$common"
fi
# RapidJSON (headers only): the release CMake would fetch does not compile
# with the NDK's clang; take this machine's package. A directory holding
# nothing but rapidjson/, so no other header of this machine gets in.
rapidjson=${RAPIDJSON_INCLUDE_DIRS:-}
if [ -z "$rapidjson" ] && command -v brew >/dev/null; then
  rapidjson=$(brew --prefix rapidjson)/include
fi
if [ -z "$rapidjson" ] && [ -f /usr/include/rapidjson/document.h ]; then
  rapidjson=$PWD/build-android-rapidjson
  mkdir -p "$rapidjson" && ln -sfn /usr/include/rapidjson "$rapidjson/rapidjson"
fi
strip=$(ls "$ndk"/toolchains/llvm/prebuilt/*/bin/llvm-strip | head -1)

STRIP=$strip ci/package.sh android-arm64 16 arm64 \
  -DCMAKE_TOOLCHAIN_FILE="$ndk/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-24 \
  -DOCPN_ANDROID_COMMON="$common" \
  -DRAPIDJSON_INCLUDE_DIRS="$rapidjson"
