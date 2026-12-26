#!/bin/sh
# Rebuilds the subset fonts from atuin/demos/fonts:
#   assets/fonts/subset.sh [path to pyftsubset]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src="$here/../../../../demos/fonts"
pyftsubset=${1:-pyftsubset}
unicodes="U+0020-007E,U+00A0-00FF,U+0100-017F,U+2010-2027,U+2030-203A,U+20AC,U+2190-21FF"
unicodes="$unicodes,U+2500-259F,U+25A0-25FF,U+2713,U+2717,U+23BF,U+23F5,U+23F8,U+23FA,U+273B"
unicodes="$unicodes,U+2B21-2B22"
for weight in Regular Bold; do
    "$pyftsubset" "$src/AtuinDemoMono-$weight.ttf" \
        --unicodes="$unicodes" --layout-features='*' --no-hinting --desubroutinize \
        --output-file="$here/AtuinDemoMono-$weight.subset.ttf"
done
