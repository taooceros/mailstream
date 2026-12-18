#!/bin/sh
# CI only (ci-publish.sh, the nightly in build.yml): runs a command with the shared Apple signing
# certificate in a throwaway keychain, the only one in the user's search list while it runs, so
# sign.sh finds the certificate. The keychain and the .p12 are deleted when it ends.
# Needs CERTIFICATE (base64 .p12) and CERTIFICATE_PASSWORD.
# Usage: scripts/ci-certificate.sh <command> [args...]
set -eu
umask 077
work=$(mktemp -d)
keychain="$work/signing.keychain-db"
password=$(openssl rand -hex 24)
cleanup() { security delete-keychain "$keychain" || true; rm -rf "$work"; }
trap cleanup EXIT
printf '%s' "$CERTIFICATE" | base64 --decode > "$work/signing.p12"
security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$work/signing.p12" -P "$CERTIFICATE_PASSWORD" -T /usr/bin/codesign -t cert -f pkcs12 -k "$keychain"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain"
security list-keychains -d user -s "$keychain"
"$@"
