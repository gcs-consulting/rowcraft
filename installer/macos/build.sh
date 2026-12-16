#!/bin/sh
# Build the Mac app (dist/Rowcraft.app) and a disk image to share it
# (dist/Rowcraft-<version>.dmg). Needs Xcode command line tools and ImageMagick.
# Set SIGN_IDENTITY to a "Developer ID Application" certificate to sign for
# other Macs; by default the app gets an ad-hoc signature (fine on this Mac).
set -e
cd "$(dirname "$0")/../.."
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
WORK=target/macos-package
APP=dist/Rowcraft.app

cargo build --release

# Icon: draw the app mark at 1024 px, then every size macOS asks for.
mkdir -p "$WORK/Rowcraft.iconset"
magick -size 1024x1024 xc:none \
  -fill "#22B48C" -draw "roundrectangle 100,100 923,923 185,185" \
  -fill "#8E5BE8" -draw "roundrectangle 512,512 923,923 120,120" \
  "$WORK/icon-1024.png"
for s in 16 32 128 256 512; do
  magick "$WORK/icon-1024.png" -resize ${s}x${s} "$WORK/Rowcraft.iconset/icon_${s}x${s}.png"
  magick "$WORK/icon-1024.png" -resize $((s * 2))x$((s * 2)) "$WORK/Rowcraft.iconset/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$WORK/Rowcraft.iconset" -o "$WORK/Rowcraft.icns"

# The app bundle (an older copy is replaced).
mkdir -p dist
if [ -d "$APP" ]; then rm -r "$APP"; fi
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/rowcraft "$APP/Contents/MacOS/rowcraft"
cp "$WORK/Rowcraft.icns" "$APP/Contents/Resources/Rowcraft.icns"
sed "s/@VERSION@/$VERSION/g" installer/macos/Info.plist > "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"
plutil -lint "$APP/Contents/Info.plist" >/dev/null

if [ -n "$SIGN_IDENTITY" ]; then
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$APP"
else
  codesign --force --sign - "$APP"
fi
codesign --verify --strict "$APP"

# Disk image with the app and a shortcut to Applications for drag-to-install.
STAGE="$WORK/dmg"
if [ -d "$STAGE" ]; then rm -r "$STAGE"; fi
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
DMG="dist/Rowcraft-$VERSION.dmg"
if [ -f "$DMG" ]; then rm "$DMG"; fi
hdiutil create -quiet -volname "Rowcraft $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMG"
echo "Built $APP and $DMG"
