#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
pkg-config --exists alsa x11 xext dbus-1 || { echo "ALSA, X11, Xext and D-Bus development packages are required." >&2; exit 1; }
mkdir -p .deps
if [[ ! -f .deps/JUCE/CMakeLists.txt ]]; then
  git clone --depth 1 --branch 8.0.9 https://github.com/juce-framework/JUCE.git .deps/JUCE
fi
local_deps_ready=true
for pc in freetype2 fontconfig xinerama xrandr xcursor; do
  [[ -f ".deps/sysroot/usr/lib/x86_64-linux-gnu/pkgconfig/$pc.pc" ]] || local_deps_ready=false
done
if ! pkg-config --exists freetype2 fontconfig xinerama xrandr xcursor && [[ "$local_deps_ready" != true ]]; then
  mkdir -p .deps/packages .deps/sysroot
  (
    cd .deps/packages
    apt-get download libfreetype-dev libfreetype6 libfontconfig-dev libfontconfig1 libxinerama-dev libxrandr-dev libxcursor-dev libxfixes-dev libxrender-dev
    for package in ./*.deb; do dpkg-deb -x "$package" ../sysroot; done
  )
fi
cargo build --release -j "${CARGO_BUILD_JOBS:-3}"
