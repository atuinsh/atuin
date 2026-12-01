#!/usr/bin/env bash
# Installs ble.sh where the e2e tests expect it (~/.local/share/blesh).
set -euo pipefail

# lib.sh is checked on its own; shellcheck only follows sources with -x.
# shellcheck disable=SC1091
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

version=0.4.0-devel3
sha256=c8612ee612bc6b10dbfd6e85c6cbdfd7caf152a12d1f9de22ea0a9d735b3080c
mkdir -p "$HOME/.local/share"
fetch_verified "https://github.com/akinomyoga/ble.sh/releases/download/v${version}/ble-${version}.tar.xz" \
	"$sha256" /tmp/blesh.tar.xz
tar xJf /tmp/blesh.tar.xz -C "$HOME/.local/share"
rm -rf "$HOME/.local/share/blesh"
mv "$HOME/.local/share/ble-${version}" "$HOME/.local/share/blesh"
