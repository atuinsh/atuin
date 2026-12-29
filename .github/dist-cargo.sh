#!/usr/bin/env bash
# The `cargo` that dist runs (see build-setup.yml). `[profile.dist]` aborts on a
# panic. `atuin-server` has to unwind, so that a panic in one request doesn't
# end the server for everyone. Cargo can't set `panic` for one package, and dist
# always builds with the `dist` profile, so this overrides the profile.
set -euo pipefail

for arg in "$@"; do
  case $arg in
    *atuin-server*) export CARGO_PROFILE_DIST_PANIC=unwind ;;
  esac
done

# Build scripts read `CARGO`, and must get the real one.
unset CARGO
exec cargo "$@"
