#!/usr/bin/env bash
# Writes src/sys.rs: the parts of libghostty-vt's headers that this crate names. Run it after naming
# another one or moving to another release, with the `include` folder of the release's source:
# `cargo install bindgen-cli --version 0.72.1`, then `bindings.sh path/to/include`.
set -euo pipefail
include=$1
cd "$(dirname "$0")"
run() {
  bindgen "$include/ghostty/vt.h" "$@" --no-layout-tests --no-doc-comments --use-core \
    --disable-header-comment --default-enum-style consts --no-prepend-enum-name \
    --rust-edition 2024 --rust-target 1.85 -- -I"$include"
}
named() { cat src/{lib,images,input,picture,select}.rs | grep -oE "$1" | sort -u; }
constants=$(named 'GHOSTTY_[A-Z0-9_]+')
# A constant comes with the type it is of.
types=$(run --allowlist-type 'Ghostty.*' | tr -d '\n' | sed 's/pub const /\n/g' |
  grep -wF "$constants" | grep -oE '^[A-Z0-9_]+: Ghostty[A-Za-z0-9]+' | sed 's/.*: //')
{
  echo "//! Written by \`bindings.sh\` from the headers of libghostty-vt."
  echo
  run --allowlist-function "$(named 'ghostty_[a-z0-9_]+' | paste -sd'|')" \
    --allowlist-var "$(paste -sd'|' <<< "$constants")" \
    --allowlist-type "$(sort -u <<< "$types"$'\n'"$(named 'Ghostty[A-Z][A-Za-z0-9]+')" | paste -sd'|')"
} > sys.new
mv sys.new src/sys.rs
