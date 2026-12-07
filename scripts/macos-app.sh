#!/bin/sh
# Builds Lumora.app for macOS into target/release/Lumora.app.
#   scripts/macos-app.sh
set -eu
cd "$(dirname "$0")/.."
# rust-toolchain.toml pins the Windows toolchain for the dev PC.
export RUSTUP_TOOLCHAIN=stable

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=target/release/Lumora.app

cargo build --release --locked
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/lumora target/release/lumora-cli "$APP/Contents/MacOS/"
cargo run --quiet --release --example macos_icns -- "$APP/Contents/Resources/Lumora.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Lumora</string>
  <key>CFBundleDisplayName</key><string>Lumora</string>
  <key>CFBundleIdentifier</key><string>app.lumora</string>
  <key>CFBundleExecutable</key><string>lumora</string>
  <key>CFBundleIconFile</key><string>Lumora</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Lumora records your microphone into clips when you turn it on.</string>
  <key>NSAudioCaptureUsageDescription</key><string>Lumora controls the volume of each app and records game sound into clips.</string>
  <key>NSScreenCaptureUsageDescription</key><string>Lumora records the screen for instant replay clips.</string>
</dict>
</plist>
PLIST

# Ad-hoc signature, so macOS keeps permissions (screen, mic) for this copy.
xattr -cr "$APP"
codesign --force --deep --sign - "$APP"
echo "Built $APP"
