#!/bin/sh
# Bundles target/release/mailstream-nsh and target/release/mailstream (build them first:
# cargo build --release -p mailstream-nsh -p mailstream-engine --bin mailstream-nsh --bin mailstream)
# as an unsigned "Mailstream NSH.app" for scripts/install.sh: the Apple Intelligence tagger,
# the shared Mailstream app icon and an Info.plist with CFBundleIdentifier dev.mailstream.Mailstream
# (matching scripts/sign.sh's signing identifier so macOS usernotificationsd allows notifications
# and the login Keychain item stays shared). No OAuth clients or push settings: the engine reads
# those from config.json in the support directory (scripts/app-config.sh).
# Usage: scripts/nsh-bundle.sh [APP]    (default build/Mailstream NSH.app)
# BUILD_NUMBER (default 1) sets CFBundleVersion.
set -eu
cd "$(dirname "$0")/.."
app=${1:-build/Mailstream NSH.app}
build=${BUILD_NUMBER:-1}

case "${SDKROOT:-}" in
  ""|/Library/Developer/CommandLineTools/*)
    sdk=$(xcrun --sdk macosx --show-sdk-path 2>/dev/null || true)
    [ -n "$sdk" ] && export SDKROOT="$sdk"
    ;;
esac

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/mailstream-nsh "$app/Contents/MacOS/"
cp target/release/mailstream "$app/Contents/MacOS/"
python3 scripts/apple-tagger.py "$app/Contents/MacOS/mailstream-apple-tagger"

iconset=$(mktemp -d)/AppIcon.iconset
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z $size $size GPUI/assets/AppIcon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
  [ $size = 512 ] || sips -z $((size * 2)) $((size * 2)) GPUI/assets/AppIcon.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$iconset")"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Mailstream NSH</string>
  <key>CFBundleDisplayName</key><string>Mailstream NSH</string>
  <key>CFBundleExecutable</key><string>mailstream-nsh</string>
  <key>CFBundleIdentifier</key><string>dev.mailstream.Mailstream</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>$build</string>
  <key>LSMinimumSystemVersion</key><string>26.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticTermination</key><false/>
</dict></plist>
PLIST
