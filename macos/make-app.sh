#!/bin/sh
# Makes or updates Hilera.app in a folder. The app has a link to the program and no copy of it, so
# it always starts the installed version.
set -eu

if [ $# -ne 2 ]; then
    echo "usage: make-app.sh <program> <folder>" >&2
    exit 2
fi
if [ ! -f "$1" ] || [ ! -x "$1" ]; then
    echo "make-app.sh: $1 is not a program" >&2
    exit 1
fi
source=$(cd "$(dirname "$0")" && pwd)
program=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
app=$2/Hilera.app

mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$source/Info.plist" "$app/Contents/Info.plist"
cp "$source/Hilera.icns" "$app/Contents/Resources/Hilera.icns"
ln -sfn "$program" "$app/Contents/MacOS/Hilera"
# Finder and the Dock look for a new icon only if the date of the app changes.
touch "$app"
echo "$app"
