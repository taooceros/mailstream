#!/bin/sh
# CI only (publish-update.yml, publish-gpui-update.yml, publish-nsh-update.yml): signs an already
# built release app with the shared certificate from a throwaway keychain (ci-certificate.sh,
# release-sign.sh, revision GITHUB_SHA) and prepares its authenticated update in build/update:
# for Mailstream NSH (a bundle carrying NSH's update configuration, MS-523) with
# mailstream-nsh-release (build it first), whose notes come from UPDATE_NOTES (a Markdown file)
# when set; for the Sparkle apps with prepare-update.py and the pinned Sparkle tools (sparkle.sh).
# The update key file is deleted when it ends.
# Needs CERTIFICATE (base64 .p12), CERTIFICATE_PASSWORD, UPDATE_KEY and GITHUB_SHA.
# Usage: scripts/ci-publish.sh <app>
set -eu
cd "$(dirname "$0")/.."
app=$1
umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
printf '%s' "$UPDATE_KEY" > "$work/update-key"
./scripts/ci-certificate.sh ./scripts/release-sign.sh "$app" "$GITHUB_SHA"
if [ -f "$app/Contents/Resources/nsh/assets/nsh-updater.json" ]; then
  target/release/mailstream-nsh-release prepare "$app" build/update --key-file "$work/update-key" \
    ${UPDATE_NOTES:+--notes "$UPDATE_NOTES"}
else
  sparkle=$(./scripts/sparkle.sh)
  python3 scripts/prepare-update.py "$app" build/update --sparkle-bin "$sparkle/bin" --key-file "$work/update-key"
fi
