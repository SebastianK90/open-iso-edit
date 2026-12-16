#!/usr/bin/env bash
# Build an AppImage from target/release/open-iso-edit.
# The binary only links glibc (X11/Wayland are loaded at runtime), so the AppDir
# needs nothing else; build on an old distro (Ubuntu 22.04) for wide glibc support.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-open-iso-edit-x86_64.AppImage}
dir=$(mktemp -d)/AppDir
mkdir -p "$dir/usr/bin"
cp target/release/open-iso-edit "$dir/usr/bin/"
cp packaging/open-iso-edit.desktop packaging/open-iso-edit.png "$dir/"
ln -s usr/bin/open-iso-edit "$dir/AppRun"
tool=${APPIMAGETOOL:-appimagetool}
if ! command -v "$tool" >/dev/null; then
  tool=$(mktemp -d)/appimagetool
  # Pinned release + checksum: the release job must not run whatever "continuous" holds today.
  curl -fsSL -o "$tool" https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
  echo "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0  $tool" | sha256sum -c -
  chmod +x "$tool"
fi
# Extract-and-run: works without FUSE (CI runners, containers).
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$tool" --no-appstream "$dir" "$out"
