#!/usr/bin/env bash
# Builds LiteMark.app and a .dmg for the current Mac's architecture, or for the
# one given: `build-macos.sh arm64` or `build-macos.sh x64`. Either kind of Mac
# can build both, once `rustup target add` has added the other one's target.
# The app is ad-hoc signed, not notarized: on first launch right-click the app and choose Open.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -n 1)"
case "${1:-$(uname -m)}" in
    arm64) ARCH="arm64" TARGET="aarch64-apple-darwin" MACHO_ARCH="arm64" ;;
    x64 | x86_64) ARCH="x64" TARGET="x86_64-apple-darwin" MACHO_ARCH="x86_64" ;;
    *) echo "Unknown architecture: ${1:-$(uname -m)} (use arm64 or x64)" >&2; exit 1 ;;
esac
OUT="$ROOT_DIR/build"
APP="$OUT/LiteMark.app"
DMG="$OUT/LiteMark-${VERSION}-macos-${ARCH}.dmg"

cd "$ROOT_DIR"
# Without an argument: cargo's own target, in the usual target/release.
BIN_DIR="target/release"
if [ -n "${1:-}" ]; then
    cargo build --release --target "$TARGET"
    BIN_DIR="target/$TARGET/release"
else
    cargo build --release
fi
FOUND="$(lipo -archs "$BIN_DIR/litemark")"
if [ "$FOUND" != "$MACHO_ARCH" ]; then
    echo "Built for $FOUND, expected $MACHO_ARCH" >&2
    exit 1
fi

rm -rf "$APP" "$OUT/dmg-staging" "$OUT/LiteMark.iconset"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$OUT/LiteMark.iconset"
cp "$BIN_DIR/litemark" "$APP/Contents/MacOS/litemark"
cp LICENSE THIRD_PARTY_NOTICES.md "$APP/Contents/Resources/"

# icns from the hicolor PNGs
H="$ROOT_DIR/assets/icons/hicolor"
I="$OUT/LiteMark.iconset"
cp "$H/16x16/apps/litemark.png"   "$I/icon_16x16.png"
cp "$H/32x32/apps/litemark.png"   "$I/icon_16x16@2x.png"
cp "$H/32x32/apps/litemark.png"   "$I/icon_32x32.png"
cp "$H/64x64/apps/litemark.png"   "$I/icon_32x32@2x.png"
cp "$H/128x128/apps/litemark.png" "$I/icon_128x128.png"
cp "$H/256x256/apps/litemark.png" "$I/icon_128x128@2x.png"
cp "$H/256x256/apps/litemark.png" "$I/icon_256x256.png"
cp "$H/512x512/apps/litemark.png" "$I/icon_256x256@2x.png"
cp "$H/512x512/apps/litemark.png" "$I/icon_512x512.png"
iconutil -c icns "$I" -o "$APP/Contents/Resources/litemark.icns"
rm -rf "$I"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>LiteMark</string>
    <key>CFBundleDisplayName</key><string>LiteMark</string>
    <key>CFBundleIdentifier</key><string>io.github.sira-pel.litemark</string>
    <key>CFBundleExecutable</key><string>litemark</string>
    <key>CFBundleIconFile</key><string>litemark</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>CFBundleVersion</key><string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>Markdown and text</string>
            <key>CFBundleTypeRole</key><string>Editor</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>CFBundleTypeExtensions</key><array><string>md</string><string>markdown</string><string>txt</string></array>
        </dict>
    </array>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$APP"

mkdir -p "$OUT/dmg-staging"
cp -R "$APP" "$OUT/dmg-staging/"
ln -s /Applications "$OUT/dmg-staging/Applications"
rm -f "$DMG"
hdiutil create -volname "LiteMark" -srcfolder "$OUT/dmg-staging" -ov -format UDZO "$DMG"
rm -rf "$OUT/dmg-staging"

( cd "$OUT" && shasum -a 256 "$(basename "$DMG")" > "SHA256SUMS-macos-${ARCH}.txt" )
echo "Built $DMG"
