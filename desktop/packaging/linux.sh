#!/bin/sh
# linux.sh <binary> <x64|arm64>  (run from desktop/ on Linux)
# Writes lupo-linux-<arch>.deb, .rpm, .AppImage and .tar.gz (for install.sh).
set -eu
bin=$1 arch=$2
here=$(cd "$(dirname "$0")" && pwd)
version=$(grep -m1 '^version' "$here/../Cargo.toml" | cut -d'"' -f2)
case $arch in
  x64) deb=amd64 rpm=x86_64 sum=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 ;;
  arm64) deb=arm64 rpm=aarch64 sum=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158 ;;
esac
out=$(pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

root=$work/root
install -Dm755 "$bin" "$root/usr/bin/lupo"
install -Dm644 "$here/lupo.desktop" "$root/usr/share/applications/lupo.desktop"
mkdir -p "$root/usr/share/icons" && cp -R "$here/hicolor" "$root/usr/share/icons/"

# tar.gz
mkdir "$work/tar"
cp "$root/usr/bin/lupo" "$here/icon-256.png" "$work/tar/"
tar -czf "$out/lupo-linux-$arch.tar.gz" -C "$work/tar" lupo icon-256.png

# deb
cp -a "$root" "$work/deb"
mkdir "$work/deb/DEBIAN"
cat > "$work/deb/DEBIAN/control" <<CONTROL
Package: lupo
Version: $version
Architecture: $deb
Maintainer: marcusccp <marcusccp@users.noreply.github.com>
Depends: libc6 (>= 2.35), libfontconfig1, libfreetype6, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libx11-xcb1, libvulkan1, mesa-vulkan-drivers | nvidia-driver, curl, ca-certificates
Recommends: fonts-noto-cjk
Section: video
Priority: optional
Homepage: https://github.com/marcusccp/lupo
Description: Video and audio downloader
 Downloads videos and audio from YouTube and many other sites.
CONTROL
dpkg-deb -Zxz -z9 --root-owner-group --build "$work/deb" "$out/lupo-linux-$arch.deb" >/dev/null

# rpm
cat > "$work/lupo.spec" <<SPEC
%define debug_package %{nil}
%define __strip /bin/true
Name: lupo
Version: $version
Release: 1
Summary: Video and audio downloader
License: MIT
URL: https://github.com/marcusccp/lupo
Requires: curl, ca-certificates, vulkan-loader, mesa-vulkan-drivers, libxkbcommon-x11
Recommends: google-noto-sans-cjk-fonts
%description
Downloads videos and audio from YouTube and many other sites.
%install
mkdir -p %{buildroot}
cp -a $root/. %{buildroot}/
%files
/usr/bin/lupo
/usr/share/applications/lupo.desktop
/usr/share/icons/hicolor/*/apps/lupo.*
SPEC
rpmbuild -bb --quiet --target "$rpm" --define "_topdir $work/rpm" --define "_binary_payload w9.xzdio" "$work/lupo.spec"
cp "$work"/rpm/RPMS/*/*.rpm "$out/lupo-linux-$arch.rpm"

# AppImage
cp -a "$root" "$work/AppDir"
cp "$here/lupo.desktop" "$here/icon-256.png" "$work/AppDir/"
mv "$work/AppDir/icon-256.png" "$work/AppDir/lupo.png"
ln -s usr/bin/lupo "$work/AppDir/AppRun"
curl -fsSL -o "$work/appimagetool" "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-$rpm.AppImage"
echo "$sum  $work/appimagetool" | sha256sum -c --quiet
chmod +x "$work/appimagetool"
ARCH=$rpm APPIMAGE_EXTRACT_AND_RUN=1 "$work/appimagetool" --no-appstream "$work/AppDir" "$out/lupo-linux-$arch.AppImage" >/dev/null 2>&1
