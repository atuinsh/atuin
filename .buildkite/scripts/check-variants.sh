#!/usr/bin/env bash
# Checks the feature sets and the release profile that
# `cargo check --all-features` doesn't build. Runs after toolchain.sh and the
# target cache restore.
set -euo pipefail

# shellcheck source=lib.sh disable=SC1091
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

section ":mag: check (no features)" cargo check --no-default-features --workspace
section ":mag: check (sync)" cargo check --no-default-features --features sync --workspace
section ":mag: check (server)" cargo check -p atuin-server
section ":mag: check (client only)" cargo check --no-default-features --features client --workspace
# The README's `cargo install` for a binary without the AI features, so keep
# the two feature lists in sync.
section ":mag: check (without ai)" cargo check -p atuin --locked --no-default-features --features client,sync,check-update,daemon,pty-proxy
section ":mag: check (release profile)" cargo check --workspace --locked --release
