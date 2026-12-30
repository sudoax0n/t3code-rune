#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export OUT="$PWD/out" SERVER="$PWD/server" VERSION=${VERSION:-0.1.0}
ARCH=$(node -p process.arch)
export ARCH
case "${TARGET_PLATFORM:-$(node -p process.platform)}" in
  linux) platform=linux ;;
  darwin) platform=macos ;;
  win32) platform=windows ;;
  *) exit 1 ;;
esac
cd apps/desktop-rune
export BINARY="$PWD/target/release/t3code"
if [[ $platform == windows ]]; then
  if [[ $(node -p process.platform) != win32 ]]; then
    export ARCH=x64 BINARY="$PWD/target/x86_64-pc-windows-msvc/release/t3code"
  fi
  BINARY+=.exe
elif [[ $platform == macos && ${TARGET_CPU:-$ARCH} != "$ARCH" ]]; then
  [[ $TARGET_CPU == x64 ]] || { echo "only Intel Macs are cross-compiled" >&2; exit 1; }
  export ARCH=x64 BINARY="$PWD/target/x86_64-apple-darwin/release/t3code"
fi
bash "packaging/$platform/build.sh"
