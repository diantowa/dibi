#!/usr/bin/env bash
# Builds DiBi.app for macOS as one universal binary (Apple Silicon + Intel), signs it ad hoc and puts it in a
# disk image (dist/DiBi-<version>-macos-universal.dmg) with an Applications link to drag it onto.
# Ad hoc signing is free and needs no Apple account; the first launch of a downloaded copy still asks for "Open Anyway"
# (README.md). A Developer ID signature and notarization can be added here later without changing the build.
#
#   scripts/package-macos.sh                 # builds both targets, then packages
#   SKIP_BUILD=1 scripts/package-macos.sh    # packages binaries already in target/<triple>/release
#
# Needs: macOS with Xcode command line tools, `rustup target add aarch64-apple-darwin x86_64-apple-darwin`.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=${VERSION:-$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)}
TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)

if [ -z "${SKIP_BUILD:-}" ]; then
  for t in "${TARGETS[@]}"; do
    cargo build --release --locked -p dibi-app --target "$t"
  done
fi

APP=dist/DiBi.app
rm -rf dist
mkdir -p "$APP/Contents/MacOS"
BINS=()
for t in "${TARGETS[@]}"; do BINS+=("target/$t/release/dibi-app"); done
lipo -create -output "$APP/Contents/MacOS/dibi-app" "${BINS[@]}"

cat >"$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>DiBi</string>
  <key>CFBundleDisplayName</key><string>DiBi</string>
  <key>CFBundleIdentifier</key><string>io.github.diantowa.dibi</string>
  <key>CFBundleExecutable</key><string>dibi-app</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

codesign --force --sign - "$APP"
codesign --verify --strict "$APP"
lipo -info "$APP/Contents/MacOS/dibi-app"

# The disk image shows DiBi.app next to a link to /Applications: the usual "drag to install".
STAGE=dist/dmg
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
DMG="dist/DiBi-$VERSION-macos-universal.dmg"
# hdiutil sometimes fails with "Resource busy" on CI machines; a retry is enough.
for attempt in 1 2 3; do
  hdiutil create -volname "DiBi $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG" && break
  [ "$attempt" = 3 ] && exit 1
  sleep 5
done
rm -rf "$STAGE"
hdiutil verify "$DMG"
echo "$DMG"
