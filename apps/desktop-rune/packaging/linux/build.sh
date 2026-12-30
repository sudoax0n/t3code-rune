#!/usr/bin/env bash
# Builds a .deb and, when `appimagetool` is on PATH, an AppImage. See ../common.sh for the inputs.
source "$(dirname "${BASH_SOURCE[0]}")/../common.sh"
HERE=$ROOT/apps/desktop-rune/packaging/linux
ID=io.github.vkpdeveloper.t3coderune
# Its own name, so it installs beside the Electron app's `t3code` package.
PACKAGE=t3-code-rune
if [[ $ARCH == arm64 ]]; then DEB_ARCH=arm64 LINUX_ARCH=aarch64 SUFFIX=-linux-arm64
else DEB_ARCH=amd64 LINUX_ARCH=x86_64 SUFFIX=-linux; fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# stage <root> [package type]
stage() {
  local lib=$1/usr/lib/$PACKAGE size
  install -Dm755 "$BINARY" "$lib/t3code"
  stage_resources "$lib/resources" "${2:-}"
  mkdir -p "$1/usr/bin"
  ln -s "../lib/$PACKAGE/t3code" "$1/usr/bin/$PACKAGE"
  install -Dm644 "$HERE/$ID.desktop" "$1/usr/share/applications/$ID.desktop"
  install -Dm644 "$HERE/$ID.metainfo.xml" "$1/usr/share/metainfo/$ID.metainfo.xml"
  install -Dm644 "$ROOT/LICENSE" "$1/usr/share/doc/$PACKAGE/copyright"
  for size in 32 64 128 256 512; do
    mkdir -p "$1/usr/share/icons/hicolor/${size}x$size/apps"
    convert "$ICONS" -resize "${size}x$size" \
      "$1/usr/share/icons/hicolor/${size}x$size/apps/$ID.png"
  done
}

DEB=$WORK/deb
stage "$DEB" deb
mkdir "$DEB/DEBIAN"
cat > "$DEB/DEBIAN/control" <<CONTROL
Package: $PACKAGE
Version: ${VERSION/-/\~}
Architecture: $DEB_ARCH
Maintainer: T3 Code Rune contributors <vkpdeveloper@users.noreply.github.com>
Installed-Size: $(du -sk "$DEB/usr" | cut -f1)
Depends: libatomic1, libc6, libgcc-s1, libfontconfig1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libxcb1, libvulkan1, libasound2t64 | libasound2, xdg-utils
Recommends: mesa-vulkan-drivers, xdg-desktop-portal, pkexec | policykit-1
Section: devel
Priority: optional
Homepage: https://github.com/vkpdeveloper/t3code-rune
Description: Unofficial desktop GUI for coding agents
CONTROL
for hook in postinst postrm; do
  cat > "$DEB/DEBIAN/$hook" <<'HOOK'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q /usr/share/icons/hicolor || true
fi
HOOK
  chmod 755 "$DEB/DEBIAN/$hook"
done
chmod -R u=rwX,go=rX "$DEB"
FILES=("$OUT/t3-code-rune-$VERSION-$DEB_ARCH.deb")
# Spend extra compression time only on installers we publish.
level=10
if [[ ${GITHUB_REF:-} == refs/tags/v* ]]; then level=19; fi
dpkg-deb -Zzstd -z"$level" --root-owner-group --build "$DEB" "${FILES[0]}"

if command -v appimagetool > /dev/null; then
  APP=$WORK/AppDir
  stage "$APP"
  ln -s "usr/lib/$PACKAGE/t3code" "$APP/AppRun"
  cp "$HERE/$ID.desktop" "$APP/"
  cp "$APP/usr/share/icons/hicolor/512x512/apps/$ID.png" "$APP/$ID.png"
  ln -s "$ID.png" "$APP/.DirIcon"
  # No version in the name: an update replaces the file under the name it has.
  FILES+=("$OUT/t3-code-rune-$LINUX_ARCH.AppImage")
  ARCH=$LINUX_ARCH appimagetool --comp zstd \
    --mksquashfs-opt -b --mksquashfs-opt 1M \
    --mksquashfs-opt -Xcompression-level --mksquashfs-opt 19 "$APP" "${FILES[1]}"
else
  echo "appimagetool not found, no AppImage was built" >&2
fi
write_manifest "$SUFFIX" "${FILES[@]}"
