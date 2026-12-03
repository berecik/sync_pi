#!/bin/sh
# ci/package.sh TARGET TARGET_VERSION ARCH [cmake options...]
#
# Builds the plugin and packs it the way OpenCPN's plugin installer takes it:
#   dist/Sync-<version>_<target>-<target version>-<arch>.tar.gz   the tarball
#   dist/Sync-<version>-<target>-<target version>-<arch>.xml      its catalog entry
# TARGET, TARGET_VERSION and ARCH are the catalog's names for where the
# tarball fits: darwin-wx32 10 "arm64;x86_64", flatpak-x86_64 24.08 x86_64,
# debian-x86_64 12 x86_64 ...
# RELEASE_URL (environment): where the tarballs of this version will be
# downloaded from; default: this repository's release of the version tag.
set -eu
target=$1 target_version=$2 arch=$3
shift 3
cd "$(dirname "$0")/.."

version=$(sed -n 's/^project(sync_pi VERSION \([0-9.]*\).*/\1/p' CMakeLists.txt)
arch_tag=$(echo "$arch" | tr ';' '-')
name="Sync-${version}_${target}-${target_version}-${arch_tag}"
url_base=${RELEASE_URL:-https://github.com/berecik/sync_pi/releases/download/v$version}
build=${BUILD_DIR:-build-$target-$target_version}

cmake -S . -B "$build" -DSYNC_PACKAGE=ON -DCMAKE_BUILD_TYPE=Release "$@" >/dev/null
cmake --build "$build"

rm -rf "dist/$name" && mkdir -p dist
cmake --install "$build" --prefix "$PWD/dist/$name" >/dev/null
# STRIP (environment): the strip of the toolchain, when building for another system.
find "dist/$name" \( -name '*.so' -o -name '*.dylib' \) -exec ${STRIP:-strip} -x {} \;
# Stripping drops the ad-hoc signature the linker made; without one macOS on
# Apple silicon refuses to load the library.
if [ "$(uname)" = Darwin ] && [ -z "${STRIP:-}" ]; then
  find "dist/$name" -name '*.dylib' -exec codesign --force --sign - {} \;
fi

metadata() {  # $1: lines for the tarball, or nothing inside the tarball itself
  cat <<XML
<?xml version="1.0" encoding="UTF-8"?>
<plugin version="1">
  <name>Sync</name>
  <version>$version</version>
  <release>0</release>
  <summary>Keeps several OpenCPN instances in step: view, routes, NMEA data</summary>

  <api-version>1.20</api-version>
  <open-source>yes</open-source>
  <author>beret</author>
  <source>https://github.com/berecik/sync_pi</source>
  <info-url>https://github.com/berecik/sync_pi/blob/v$version/README.md</info-url>

  <description>Keeps several running OpenCPN instances in step, on one boat or
across networks: chart position and zoom, display switches, waypoints and
routes. What one instance receives (NMEA 0183, AIS, NMEA 2000) is shared with
the others. Nodes find each other without configuration, over the local
networks, across VPNs, and through a shared NMEA 2000 or NMEA 0183 bus. A
built-in gateway serves browsers and phones. Needs OpenCPN 5.12 or later;
sharing of NMEA 2000 data needs 5.14. Experimental: not yet tested on real
instrument buses.</description>

  <target>$target</target>
  <target-version>$target_version</target-version>
  <target-arch>$arch</target-arch>
$1</plugin>
XML
}

metadata "" > "dist/$name/metadata.xml"
tar -C dist -czf "dist/$name.tar.gz" "$name"
if command -v sha256sum >/dev/null; then
  sum=$(sha256sum "dist/$name.tar.gz" | cut -d' ' -f1)
else
  sum=$(shasum -a 256 "dist/$name.tar.gz" | cut -d' ' -f1)
fi
metadata "  <tarball-url>$url_base/$name.tar.gz</tarball-url>
  <tarball-checksum>$sum</tarball-checksum>
" > "dist/Sync-$version-$target-$target_version-$arch_tag.xml"
rm -rf "dist/$name"
ls -l "dist/$name.tar.gz" "dist/Sync-$version-$target-$target_version-$arch_tag.xml"
