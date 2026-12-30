#!/usr/bin/env bash
# Builds T3 Code Rune.app and a .dmg. Runs on macOS. See ../common.sh for the inputs.
# DATA_HOME is for a Mac that keeps using the Electron app: an absolute folder this app uses instead
# of ~/.t3-code-rune, so both can be open. It then leaves t3code:// links to that app.
# SIGN_IDENTITY names a Developer ID. Without it the app is signed for this Mac only.
# BROWSER_PASSKEYS_PROFILE optionally names an approved Developer ID provisioning profile.
# Notarizing is left to the release job: xcrun notarytool submit, then xcrun stapler staple. Stapling
# changes the files, so make the .zip from the stapled app and write the manifest after it.
source "$(dirname "${BASH_SOURCE[0]}")/../common.sh"
HERE=$ROOT/apps/desktop-rune/packaging/macos
if [[ $ARCH == x64 ]]; then MAC_ARCH=x86_64 SUFFIX=-mac-x64
else MAC_ARCH=arm64 SUFFIX=-mac; fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
APP="$WORK/dmg/T3 Code Rune.app"
mkdir -p "$APP/Contents/MacOS"
install -m 755 "$BINARY" "$APP/Contents/MacOS/t3code"
# A copy with its own DATA_HOME gets no package type: the published app would drop that setting, so
# this one never replaces itself with it.
stage_resources "$APP/Contents/Resources" "$([[ -n ${DATA_HOME:-} ]] || echo mac)"
# SpeechAnalyzer was introduced in the macOS 26 SDK. Sign the helper with the other resources.
if [[ $(xcrun --sdk macosx --show-sdk-version | cut -d. -f1) -ge 26 ]]; then
  xcrun swiftc -parse-as-library -O -target "${MAC_ARCH}-apple-macosx13.0" \
    "$HERE/AppleSpeech.swift" -o "$APP/Contents/Resources/t3-apple-speech"
fi
sed "s/@VERSION@/$VERSION/" "$HERE/Info.plist" > "$APP/Contents/Info.plist"
if [[ -n ${DATA_HOME:-} ]]; then
  [[ $DATA_HOME == /* ]] || { echo "DATA_HOME must be absolute" >&2; exit 1; }
  plutil -insert LSEnvironment -json '{}' "$APP/Contents/Info.plist"
  plutil -insert LSEnvironment.T3CODE_HOME -string "$DATA_HOME" "$APP/Contents/Info.plist"
  plutil -remove CFBundleURLTypes.0 "$APP/Contents/Info.plist"
fi
plutil -lint "$APP/Contents/Info.plist"

SET=$WORK/icon.iconset
mkdir "$SET"
for size in 16 32 128 256 512; do
  sips -z $size $size "$ICONS" --out "$SET/icon_${size}x$size.png" > /dev/null
  sips -z $((size * 2)) $((size * 2)) "$ICONS" \
    --out "$SET/icon_${size}x$size@2x.png" > /dev/null
done
iconutil -c icns "$SET" -o "$APP/Contents/Resources/icon.icns"

# A program for the other processor would only fail once someone opens the app.
lipo "$APP/Contents/MacOS/t3code" -verify_arch "$MAC_ARCH"
IDENTITY=${SIGN_IDENTITY:--}
SIGN=(codesign --force --options runtime --sign "$IDENTITY")
if [[ $IDENTITY != - ]]; then SIGN+=(--timestamp); fi
# Inside out: the app's signature covers the programs in it.
find "$APP/Contents/Resources" -type f -print0 | while IFS= read -r -d '' file; do
  if file -b "$file" | grep -q '^Mach-O'; then
    lipo "$file" -verify_arch "$MAC_ARCH" || { echo "$file is not for $MAC_ARCH" >&2; exit 1; }
    # Local builds can use Node from PATH. Bundled Node only needs its exported symbols for addons.
    if [[ $file == "$APP/Contents/Resources/node" ]]; then strip -x "$file"; fi
    "${SIGN[@]}" --entitlements "$HERE/entitlements.plist" "$file"
  fi
done
# WKWebView handles the passkey prompt and account selection. Never give the browser
# entitlement to bundled programs, or claim it in ad hoc or unapproved releases.
entitlements="$HERE/entitlements.plist"
if [[ -n ${BROWSER_PASSKEYS_PROFILE:-} ]]; then
  [[ $IDENTITY != - ]] || { echo "Browser passkeys require a Developer ID" >&2; exit 1; }
  profile="$APP/Contents/embedded.provisionprofile"
  cp "$BROWSER_PASSKEYS_PROFILE" "$profile"
  security cms -D -i "$profile" | python3 "$HERE/passkeys.py" \
    "$APP/Contents/Info.plist" "$entitlements" > "$WORK/app-entitlements.plist"
  plutil -insert T3BrowserPasskeys -bool YES "$APP/Contents/Info.plist"
  entitlements="$WORK/app-entitlements.plist"
fi
"${SIGN[@]}" --entitlements "$entitlements" "$APP"
# macOS can keep files compressed on disk and unpack them as it reads them, which halves the installed
# size. Copying the app out of the disk image with macOS keeps them that way.
if ditto --hfsCompression "$APP" "$WORK/small.app" && codesign --verify --deep --strict "$WORK/small.app"; then
  rm -rf "$APP"
  mv "$WORK/small.app" "$APP"
else
  rm -rf "$WORK/small.app"
  codesign --verify --deep --strict "$APP"
fi

ln -s /Applications "$WORK/dmg/Applications"
DMG=$OUT/t3-code-rune-$VERSION-$ARCH.dmg
hdiutil create -volname "T3 Code Rune $VERSION" -srcfolder "$WORK/dmg" -ov -format UDZO "$DMG"
if [[ $IDENTITY != - ]]; then codesign --sign "$IDENTITY" --timestamp "$DMG"; fi
# The app updates itself from the .zip. People download the .dmg.
ZIP=$OUT/t3-code-rune-$VERSION-$ARCH.zip
ditto -c -k --sequesterRsrc --keepParent "$APP" "$ZIP"
write_manifest "$SUFFIX" "$ZIP" "$DMG"
