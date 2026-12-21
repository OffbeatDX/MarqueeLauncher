#!/usr/bin/env bash
# Check a staged marqueelauncher-bin package without installing it.
set -euo pipefail

cd "${1:-$(dirname "$0")}"
pkg=marqueelauncher-bin
version=$(awk '$1 == "pkgver" {print $3}' "$pkg/.SRCINFO")
id=app.marqueelauncher.MarqueeLauncher
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

echo "Checking $pkg $version"
(cd "$pkg" && makepkg --printsrcinfo | diff -u .SRCINFO -)
archive=$(cd "$pkg" && makepkg --packagelist)
if [[ ! -f $archive ]]; then
    echo "Missing built package $archive (run makepkg inside $PWD/$pkg first)." >&2
    exit 1
fi

bsdtar -xf "$archive" -C "$work" usr
cd "$work/usr"
[[ $(bin/marqueelauncher --version) == "Marquee Launcher $version" ]]
[[ bin/marqueelauncher -ef bin/MarqueeLauncher ]]
[[ ! -e lib && ! -e share/fonts ]]

desktop-file-validate "share/applications/$id.desktop"
appstreamcli validate --no-net "share/metainfo/$id.metainfo.xml"
grep -Fq "<release version=\"$version\"" "share/metainfo/$id.metainfo.xml"
for size in 16 22 24 32 48 64 128 256; do
    icons="share/icons/hicolor/${size}x${size}/apps"
    test -s "$icons/$id.png"
    [[ "$icons/marqueelauncher.png" -ef "$icons/$id.png" ]]
done

test -s share/doc/marquee-launcher/README.md
test -s share/doc/marquee-launcher/LICENSE.txt
test -s share/doc/marquee-launcher/THIRD-PARTY-NOTICES.txt
test -s "share/licenses/$pkg/LICENSE"
test -s "share/licenses/$pkg/THIRD-PARTY-NOTICES.txt"
grep -Fq "Marquee Launcher $version" share/doc/marquee-launcher/THIRD-PARTY-NOTICES.txt
echo "Arch package checks passed."
