#!/bin/sh
# macos.sh <binary> <arm64|x64|universal>  (run from desktop/ on a Mac)
# Writes lupo-macos-<name>.dmg (to download) and .tar.gz (for install.sh).
set -eu
bin=$1 name=$2
here=$(cd "$(dirname "$0")" && pwd)
version=$(grep -m1 '^version' "$here/../Cargo.toml" | cut -d'"' -f2)

rm -rf dist && mkdir -p dist/Lupo.app/Contents/MacOS dist/Lupo.app/Contents/Resources
cp "$here/Lupo.icns" dist/Lupo.app/Contents/Resources/Lupo.icns
install -m 755 "$bin" dist/Lupo.app/Contents/MacOS/lupo
sed "s/VERSION/$version/" "$here/Info.plist" > dist/Lupo.app/Contents/Info.plist
# Ad-hoc signature: Apple silicon refuses to run unsigned code
codesign --force --deep --sign - dist/Lupo.app

tar -czf "lupo-macos-$name.tar.gz" -C dist Lupo.app
ln -s /Applications dist/Applications
# ULMO is LZMA (macOS 10.15+), about a fifth smaller than UDZO.
# On CI runners hdiutil sometimes fails with "Resource busy" while the new files are scanned; try again
for try in 1 2 3 4 5; do
  hdiutil create -volname Lupo -srcfolder dist -ov -format ULMO "lupo-macos-$name.dmg" >/dev/null && break
  [ "$try" -lt 5 ] || exit 1
  sleep 10
done
