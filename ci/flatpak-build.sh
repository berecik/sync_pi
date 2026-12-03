#!/bin/sh
# ci/flatpak-build.sh [RUNTIME_VERSION]
#
# Builds the tarball for the Flatpak OpenCPN inside that Flatpak's own SDK,
# so the plugin is compiled against the wxWidgets OpenCPN was. Needs, for the
# current user:
#   flatpak install --user flathub org.opencpn.OpenCPN \
#       org.freedesktop.Sdk//25.08 org.freedesktop.Sdk.Extension.rust-stable//25.08
# RUNTIME_VERSION: the freedesktop runtime of the installed OpenCPN (25.08).
set -eu
cd "$(dirname "$0")/.."
runtime=${1:-25.08}
arch=$(flatpak --default-arch)
src=$PWD
flatpak run --user --devel --share=network --filesystem="$src" --command=sh org.opencpn.OpenCPN -c "
  cd '$src' &&
  export PATH=/usr/lib/sdk/rust-stable/bin:\$PATH CARGO_HOME='$src/build-flatpak-cargo' BUILD_DIR=build-flatpak &&
  ci/package.sh flatpak-$arch $runtime $arch -G Ninja"
