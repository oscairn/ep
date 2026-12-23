#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Build one platform's single-file .clap (the oscairn-ep cdylib, renamed) from a release build.
#
#   build.sh <platform> <outdir>      e.g. build.sh macos-arm64 dist
#
# Writes <outdir>/<NAME>-<platform>.clap; the cargo target dir goes under <outdir>/build-<platform>
# (or $CARGO_TARGET_DIR when set, without cleaning it first, so CI can cache the target dir).
# Must run on a machine of the platform's OS (macos-x86_64 may cross-compile on an ARM64 Mac).
set -eu
cd "$(dirname "$0")/../.."
. tools/release/release.conf

platform=${1:?usage: build.sh <platform> <outdir>}
out=${2:?usage: build.sh <platform> <outdir>}

case $platform in
  macos-*) want=Darwin ;;
  linux-*) want=Linux ;;
  windows-*) want=Windows ;;
  *) echo "build.sh: unknown platform '$platform' (macos-*, linux-* or windows-*)" >&2; exit 2 ;;
esac
os=$(uname -s)
case $os in MINGW*|MSYS*|CYGWIN*) os=Windows ;; esac
[ "$os" = "$want" ] || {
    echo "build.sh: platform '$platform' needs $want, this is $os; build each platform on its own runner" >&2
    exit 1; }

target=""
if [ "$platform" = "macos-x86_64" ] && [ "$(uname -m)" != "x86_64" ]; then
    target="x86_64-apple-darwin"
fi

mkdir -p "$out"
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  build=$CARGO_TARGET_DIR
else
  build=$out/build-$platform
  rm -rf "$build"
fi

if [ -n "$target" ]; then
  cargo build --locked --release -p "$CARGO_PACKAGE" --target "$target" --target-dir "$build"
  release_dir=$build/$target/release
else
  cargo build --locked --release -p "$CARGO_PACKAGE" --target-dir "$build"
  release_dir=$build/release
fi

case $want in
  Darwin) lib=lib$CARGO_LIB.dylib ;;
  Linux) lib=lib$CARGO_LIB.so ;;
  Windows) lib=$CARGO_LIB.dll ;;
esac
clap=$release_dir/$lib
cp "$clap" "$out/$NAME-$platform.clap"
# The layout files ship beside the build (docs/layout-file.md): the host reads Layouts/ next to the .clap.
mkdir -p "$out/Layouts"
cp Layouts/*.json "$out/Layouts/"
echo "build.sh: built $out/$NAME-$platform.clap"
