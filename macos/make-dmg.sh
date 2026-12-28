#!/bin/sh
# Makes the files of a release from the app that "make-app.sh --copy" made: Hilera-macos-arm64.dmg
# and SHA256SUMS. It never starts the program, because the program contains the code of all
# dependencies, and this script has the secrets.
#
# HILERA_IDENTITY is the name of the certificate in the keychain. Without it, the app gets a local
# signature, which is good for a test only.
#
# NOTARY_KEY (a file), NOTARY_KEY_ID and NOTARY_ISSUER are the key of App Store Connect. With them,
# Apple notarizes the app and the DMG file.
set -eu

if [ $# -ne 2 ]; then
    echo "usage: make-dmg.sh <app> <new folder>" >&2
    exit 2
fi
source=$(cd "$(dirname "$0")" && pwd)
identity=${HILERA_IDENTITY:--}
mkdir "$2"
out=$(cd "$2" && pwd)
dmg=$out/Hilera-macos-arm64.dmg
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

sign() {
    if [ "$identity" = - ]; then
        codesign --force --sign - "$@"
    else
        codesign --force --timestamp --sign "$identity" "$@"
    fi
}

# Sends a file to Apple and waits for the answer.
notarize() {
    set -- "$1" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER"
    file=$1
    shift
    xcrun notarytool submit "$file" "$@" --wait --timeout 30m | tee "$work/answer"
    if ! grep -q "status: Accepted" "$work/answer"; then
        id=$(sed -n 's/^ *id: //p' "$work/answer" | head -1)
        [ -z "$id" ] || xcrun notarytool log "$id" "$@" >&2 || true
        echo "make-dmg.sh: Apple did not accept $file" >&2
        exit 1
    fi
}

mkdir "$work/content"
app=$work/content/Hilera.app
ditto "$1" "$app"
# Apple notarizes only a program with the option "runtime".
sign --options runtime --entitlements "$source/Hilera.entitlements" "$app"
codesign --verify --strict "$app"
if [ "${NOTARY_KEY-}" ]; then
    # With the ticket of Apple in the app itself, its first start also works without a network.
    ditto -c -k --keepParent "$app" "$work/app.zip"
    notarize "$work/app.zip"
    xcrun stapler staple "$app"
fi

ln -s /Applications "$work/content/Applications"
hdiutil create -volname Hilera -srcfolder "$work/content" -format UDZO "$dmg"
sign "$dmg"
if [ "${NOTARY_KEY-}" ]; then
    notarize "$dmg"
    xcrun stapler staple "$dmg"
    # The same questions that macOS asks at the first start.
    spctl --assess --type execute --verbose "$app"
    # The same question that an installed app asks before it updates itself.
    codesign --verify --strict --deep -R "$source/update-requirement.txt" "$app"
    spctl --assess --type open --context context:primary-signature --verbose "$dmg"
fi
(cd "$out" && shasum -a 256 Hilera-macos-arm64.dmg >SHA256SUMS)
echo "$dmg"
