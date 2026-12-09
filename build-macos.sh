#!/bin/sh
# À lancer SUR UN MAC (Apple ne permet pas de compiler pour macOS ailleurs).
# Produit dist/sauvegarde-macos.app, universel (Apple Silicon + Intel).
#
# Prérequis : Xcode Command Line Tools (xcode-select --install) et rustup.
set -eu
cd "$(dirname "$0")"

rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin

APP=dist/sauvegarde-macos.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
lipo -create -output "$APP/Contents/MacOS/sauvegarde-macos" \
    target/aarch64-apple-darwin/release/external-backup \
    target/x86_64-apple-darwin/release/external-backup

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
mkdir -p "$APP/Contents/Resources"
cp assets/icon/icon.icns "$APP/Contents/Resources/AppIcon.icns"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Sauvegarde externe</string>
    <key>CFBundleDisplayName</key><string>Sauvegarde externe</string>
    <key>CFBundleIdentifier</key><string>local.external-backup</string>
    <key>CFBundleExecutable</key><string>sauvegarde-macos</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>${VERSION}</string>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

# Signature « ad hoc » (sans compte développeur) : nécessaire sur Apple Silicon.
codesign --force --deep --sign - "$APP"

# Archive qui conserve les droits d'exécution (un zip ordinaire les perd).
( cd dist && ditto -c -k --keepParent sauvegarde-macos.app sauvegarde-macos.zip )
ls -la dist
