#!/bin/sh
# Bundles target/release/mailstream-nsh and target/release/mailstream (build them first:
# cargo build --release -p mailstream-nsh -p mailstream-engine --bin mailstream-nsh --bin mailstream)
# as an unsigned "Mailstream NSH.app" for scripts/install.sh: the Apple Intelligence tagger,
# the shared Mailstream app icon and an Info.plist with CFBundleIdentifier dev.mailstream.Mailstream
# (matching scripts/sign.sh's signing identifier so macOS usernotificationsd allows notifications
# and the login Keychain item stays shared). No OAuth clients or push settings: the engine reads
# those from config.json in the support directory (scripts/app-config.sh).
# Usage: scripts/nsh-bundle.sh [APP]    (default build/Mailstream NSH.app)
# BUILD_NUMBER (default 1) sets CFBundleVersion and the version 0.1.BUILD_NUMBER; CI's builds take
# the number of commits up to theirs (`git rev-list --count HEAD`), so versions follow main.
# NSH_UPDATES=1 makes the bundle update itself through NSH's updater (MS-523, NSH/src/updates.rs):
# Contents/Resources/nsh/app.json (its id) and assets/nsh-updater.json (id, version, the signed
# feed in the `updates` release and its Ed25519 public key, the same as GPUI's Sparkle key). CI's
# published builds and the nightly carry it; scripts/install.sh's local installs don't, so the
# install batch keeps managing those. UPDATE_FEED and UPDATE_PUBLIC_KEY override the feed and
# key (local tests of the update path).
set -eu
cd "$(dirname "$0")/.."
app=${1:-build/Mailstream NSH.app}
build=${BUILD_NUMBER:-1}
version="0.1.$build"
feed=${UPDATE_FEED:-https://github.com/taooceros/mailstream/releases/download/updates/latest.json}
key=${UPDATE_PUBLIC_KEY:-eIwn7DyQN0GOIdjlzo6AKRm5GVCOorozSzfbC+4XG4s=}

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
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$build</string>
  <key>LSMinimumSystemVersion</key><string>26.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticTermination</key><false/>
</dict></plist>
PLIST

if [ "${NSH_UPDATES:-}" = 1 ]; then
  mkdir -p "$app/Contents/Resources/nsh/assets"
  printf '{"id":"dev.mailstream.Mailstream"}\n' > "$app/Contents/Resources/nsh/app.json"
  cat > "$app/Contents/Resources/nsh/assets/nsh-updater.json" <<JSON
{"id":"dev.mailstream.Mailstream","name":"Mailstream NSH","version":"$version","url":"$feed","publicKey":"$key"}
JSON
fi
