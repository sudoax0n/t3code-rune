#!/usr/bin/env bash
# Adds small updates to a release: release-patches.sh PATCH-TOOL OUT TAG...
# For each package in OUT that can take one, makes a file with what changed since each released TAG
# and lists it in the package's manifest. An app that finds none for its version downloads the whole
# package. Older apps pick their package by its ending and never look at these.
set -euo pipefail
tool=$1 out=$(cd "$2" && pwd)
shift 2
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# unpack PACKAGE FOLDER: as it is on disk once installed, with a deb's control files beside it
unpack() {
  case $1 in
    *.deb) dpkg-deb -R "$1" "$2" ;;
    *.zip) unzip -q "$1" -d "$2.zip" && mv "$2.zip"/*.app "$2" ;;
  esac
}

for new in "$out"/*.deb "$out"/*.zip; do
  [[ -f $new ]] || continue
  name=$(basename "$new")
  manifest=$(grep -lF "url: $name" "$out"/*.yml)
  unpack "$new" "$work/new"
  for tag in "$@"; do
    version=${tag#v}
    old=$(sed -E "s/-[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?-(amd64|arm64|x64)\./-$version-\2./" <<< "$name")
    patch=$out/${name%.*}.from-$version.patch
    gh release download "$tag" --repo "$GITHUB_REPOSITORY" --pattern "$old" --dir "$work" || continue
    unpack "$work/$old" "$work/old"
    # The installed control files are elsewhere, so the patch has to bring all of them.
    rm -rf "$work/old/DEBIAN"
    "$tool" "$work/old" "$work/new" "$patch"
    rm -rf "$work/old" "$work/old.zip" "$work/${old:?}"
    {
      grep -v '^releaseDate:' "$manifest"
      printf '  - url: %s\n    sha512: %s\n    size: %s\n' "$(basename "$patch")" \
        "$(openssl dgst -sha512 -binary "$patch" | openssl base64 -A)" "$(wc -c < "$patch" | tr -d ' ')"
      grep '^releaseDate:' "$manifest"
    } > "$work/manifest"
    cp "$work/manifest" "$manifest"
  done
  rm -rf "$work/new" "$work/new.zip"
done
