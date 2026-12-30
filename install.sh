#!/bin/sh
# Installs or updates T3 Code Rune on Linux x64 and Macs:
#   curl -fsSL https://raw.githubusercontent.com/vkpdeveloper/t3code-rune/main/install.sh | sh
set -eu

RELEASES=https://github.com/vkpdeveloper/t3code-rune/releases
ID=io.github.vkpdeveloper.t3coderune

fail() {
  echo "Error: $*" >&2
  exit 1
}

# download <manifest> <extension>: puts the checked package in $file.
download() {
  manifest=$(curl -fsSL --retry 3 --connect-timeout 15 "$RELEASES/latest/download/$1") ||
    fail "could not reach GitHub Releases."
  version=$(printf '%s\n' "$manifest" | awk '$1 == "version:" { print $2 }')
  package=$(printf '%s\n' "$manifest" | awk -v end="$2" '
    $2 == "url:" { name = $3 }
    $1 == "sha512:" && substr(name, length(name) - length(end) + 1) == end { print name, $2; exit }')
  name=${package% *}
  [ -n "$version" ] && [ -n "$name" ] || fail "the latest release has no $2 package."
  # The manifest has base64 where the checksum tools print hex.
  expected=$(printf %s "${package#* }" | base64 --decode | od -An -v -tx1 | tr -d ' \n')

  echo "Downloading T3 Code Rune $version"
  file=$tmp/$name
  # The version is in the URL, so a release published right now cannot mix two versions.
  curl -fL --progress-bar --retry 3 --connect-timeout 15 -o "$file" "$RELEASES/download/v$version/$name" ||
    fail "the download failed."
  if command -v sha512sum > /dev/null; then actual=$(sha512sum "$file"); else actual=$(shasum -a 512 "$file"); fi
  [ "${actual%% *}" = "$expected" ] || fail "the download is damaged. Run this again."
}

# Stops when the Mac app in $app is open.
check_closed() {
  pattern=$(printf %s "$app" | sed 's/[][\.*^$+?(){}|]/\\&/g')
  if pgrep -f "^$pattern/Contents/MacOS/t3code" > /dev/null; then
    fail "T3 Code Rune is open. Quit it, then run this again."
  fi
}

install_mac() {
  # A shell under Rosetta reports x86_64 on Apple silicon, so uname cannot tell.
  if [ "$(sysctl -n hw.optional.arm64 2> /dev/null)" = 1 ]; then feed=rune-mac.yml; else feed=rune-mac-x64.yml; fi
  [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 13 ] || fail "this needs macOS 13 or newer."

  folder=/Applications
  # Only administrators can write to /Applications.
  [ -w "$folder" ] || folder=$HOME/Applications
  app="$folder/T3 Code Rune.app"
  check_closed

  download "$feed" .zip
  mkdir -p "$folder"
  # Unpack beside the old app, so putting the new one in place is only a rename.
  stage=$(mktemp -d "$folder/.t3-code-rune.XXXXXX")
  ditto -x -k "$file" "$stage"
  new="$stage/T3 Code Rune.app"
  codesign --verify --deep --strict "$new" || fail "the app is damaged."
  # Files from curl are not quarantined, so Gatekeeper does not block the app. Some terminals
  # quarantine everything their commands write, so clear it for this app.
  xattr -dr com.apple.quarantine "$new" 2> /dev/null || true

  # It may have been opened during the download.
  check_closed
  # Stopping between these two renames would delete the old app with the temporary files.
  trap '' HUP INT TERM
  if [ -e "$app" ]; then mv "$app" "$stage/old.app"; fi
  if ! mv "$new" "$app"; then
    if [ -e "$stage/old.app" ] && ! mv "$stage/old.app" "$app"; then
      old=$stage/old.app
      stage=
      fail "could not write to $folder. Your old app is in $old"
    fi
    fail "could not write to $folder."
  fi
  echo "Installed T3 Code Rune $version in $folder. Open it with: open -a \"T3 Code Rune\""
}

install_linux() {
  [ "$(uname -m)" = x86_64 ] || fail "there is only a Linux package for x64."
  libc=$(getconf GNU_LIBC_VERSION 2> /dev/null | awk '{ print $2 }')
  [ "$(printf '2.39\n%s\n' "${libc:-0}" | sort -V | head -n 1)" = 2.39 ] ||
    fail "this needs glibc 2.39 or newer, such as Ubuntu 24.04, Debian 13 or Fedora 40."

  if command -v apt-get > /dev/null; then
    sudo=
    if [ "$(id -u)" != 0 ]; then
      command -v sudo > /dev/null || fail "installing the package needs sudo."
      sudo=sudo
    fi
    download rune-linux.yml .deb
    # apt reads the package as its own user.
    chmod 755 "$tmp"
    # Without this, apt would read the rest of this script as its input.
    $sudo apt-get update < /dev/null
    $sudo apt-get install -y "$file" < /dev/null
  else
    download rune-linux.yml .AppImage
    data=${XDG_DATA_HOME:-$HOME/.local/share}
    bin=$HOME/.local/bin
    chmod 755 "$file"
    (cd "$tmp" && "$file" --appimage-extract 'usr/share/*' > /dev/null) ||
      fail "could not unpack the app. Check that programs can run from $tmp."
    share=$tmp/squashfs-root/usr/share
    mkdir -p "$bin" "$data/applications" "$data/icons/hicolor"
    cp -R "$share/icons/hicolor/." "$data/icons/hicolor/"
    # The menu does not always have ~/.local/bin on PATH.
    target=$(printf %s "$bin/t3-code-rune" | sed 's/[\&|]/\\&/g')
    sed "s|^Exec=t3-code-rune|Exec=\"$target\"|" "$share/applications/$ID.desktop" \
      > "$data/applications/$ID.desktop"
    # Copy beside the old one first, so the program is never half written.
    stage=$(mktemp -d "$bin/.t3-code-rune.XXXXXX")
    cp "$file" "$stage/t3-code-rune"
    mv "$stage/t3-code-rune" "$bin/t3-code-rune"
    if command -v update-desktop-database > /dev/null; then
      update-desktop-database -q "$data/applications" || true
    fi
    command -v fusermount3 > /dev/null || command -v fusermount > /dev/null ||
      echo "Install FUSE (the fuse3 package) before you open the app."
  fi
  echo "Installed T3 Code Rune $version. Open it from your app menu."
}

# In a function, so a download of this script that stops halfway runs nothing.
main() {
  command -v curl > /dev/null || fail "this needs curl."
  stage=
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp" ${stage:+"$stage"}' EXIT
  trap 'exit 1' HUP INT TERM
  case $(uname -s) in
    Darwin) install_mac ;;
    Linux) install_linux ;;
    *) fail "this script is for Linux and Mac. On Windows, get the installer from $RELEASES" ;;
  esac
}

main
