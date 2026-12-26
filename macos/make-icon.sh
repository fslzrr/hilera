#!/bin/sh
# Makes Hilera.icns from Hilera.svg. It needs rsvg-convert, for example from "brew install librsvg".
set -eu

cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/Hilera.iconset"
for size in 16 32 128 256 512; do
    rsvg-convert -w "$size" Hilera.svg -o "$work/Hilera.iconset/icon_${size}x${size}.png"
    rsvg-convert -w $((size * 2)) Hilera.svg -o "$work/Hilera.iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$work/Hilera.iconset" -o Hilera.icns
