#!/usr/bin/env bash
# Builds the Windows installer with `makensis`, on any system. See ../common.sh for the inputs.
# Sign $BINARY before and the installer after. A signed installer needs a new manifest.
source "$(dirname "${BASH_SOURCE[0]}")/../common.sh"
HERE=$ROOT/apps/desktop-rune/packaging/windows

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cp "$BINARY" "$WORK/t3code.exe"
cp "$WINDOWS_ICON" "$WORK/icon.ico"
stage_resources "$WORK/resources" nsis

SETUP=$OUT/t3-code-rune-$VERSION-$ARCH.exe
if command -v cygpath >/dev/null; then
  WORK_WIN=$(cygpath -w "$WORK")
  SETUP_WIN=$(cygpath -w "$SETUP")
fi
# Keep the faster compressor for branch builds.
options=()
if [[ ${GITHUB_REF:-} == refs/tags/v* ]]; then options+=(-DRELEASE); fi
makensis -V2 "${options[@]}" "-DVERSION=$VERSION" "-DVERSION_NUMBERS=${VERSION%%-*}.0" "-DFILES=${WORK_WIN:-$WORK}" \
  "-DSETUP=${SETUP_WIN:-$SETUP}" "$HERE/installer.nsi"
write_manifest "" "$SETUP"
