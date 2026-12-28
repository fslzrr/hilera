#!/bin/sh
# Makes or updates Hilera.app in a folder. Usually, the app has a link to the program and no copy of
# it, so it always starts the installed version. With --copy, the app contains the program and
# the licenses, so it also works on another computer. A release uses this.
set -eu

licenses=
if [ $# -eq 4 ] && [ "$1" = --copy ]; then
    licenses=$2
    shift 2
fi
if [ $# -ne 2 ]; then
    echo "usage: make-app.sh [--copy <file with the licenses>] <program> <folder>" >&2
    exit 2
fi
if [ ! -f "$1" ] || [ ! -x "$1" ]; then
    echo "make-app.sh: $1 is not a program" >&2
    exit 1
fi
source=$(cd "$(dirname "$0")" && pwd)
program=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
app=$2/Hilera.app
version=$("$program" --version)
version=${version#hilera }

mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
sed "s/VERSION/$version/" "$source/Info.plist" >"$app/Contents/Info.plist"
cp "$source/Hilera.icns" "$app/Contents/Resources/Hilera.icns"
if [ "$licenses" ]; then
    # A copy to an old link would replace the program that the link leads to.
    rm -f "$app/Contents/MacOS/Hilera"
    cp "$program" "$app/Contents/MacOS/Hilera"
    cp "$source/../LICENSE" "$app/Contents/Resources/LICENSE.txt"
    cp "$licenses" "$app/Contents/Resources/Licenses.html"
else
    ln -sfn "$program" "$app/Contents/MacOS/Hilera"
fi
# Finder and the Dock look for a new icon only if the date of the app changes.
touch "$app"
echo "$app"
