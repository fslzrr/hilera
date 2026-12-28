#!/bin/sh
# Makes the files of a release from a program: Hilera-macos-arm64.dmg and SHA256SUMS.
#
# HILERA_IDENTITY is the name of the certificate in the keychain. Without it, the app gets a local
# signature, which is good for a test only.
#
# NOTARY_KEY (a file), NOTARY_KEY_ID and NOTARY_ISSUER are the key of App Store Connect. With them,
# Apple notarizes the app and the DMG file.
set -eu

if [ $# -ne 3 ]; then
    echo "usage: make-dmg.sh <program> <file with the licenses> <new folder>" >&2
    exit 2
fi
source=$(cd "$(dirname "$0")" && pwd)
identity=${HILERA_IDENTITY:--}
mkdir "$3"
out=$(cd "$3" && pwd)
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
        [ -z "$id" ] || xcrun notarytool log "$id" "$@" >&2
        echo "make-dmg.sh: Apple did not accept $file" >&2
        exit 1
    fi
}

mkdir "$work/content"
"$source/make-app.sh" --copy "$1" "$work/content"
app=$work/content/Hilera.app
cp "$source/../LICENSE" "$app/Contents/Resources/LICENSE.txt"
cp "$2" "$app/Contents/Resources/Licenses.html"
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
    spctl --assess --type open --context context:primary-signature --verbose "$dmg"
fi
(cd "$out" && shasum -a 256 Hilera-macos-arm64.dmg >SHA256SUMS)
echo "$dmg"
