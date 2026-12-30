# Sourced (not executed) at the start of each Rust step: installs the Rust
# toolchain and CI tools. Shared helpers (`section` etc.) come from lib.sh.
#
# Per-step knobs, set as step env:
#   RUST_TOOLCHAIN   toolchain to install (default: rust-toolchain.toml), or
#                    "none" for steps that only run prebuilt tests
#   RUST_COMPONENTS  extra rustup components, e.g. "clippy"
#   CARGO_TOOLS      prebuilt tools to install: "nextest", "deny", "bktec",
#                    "codspeed" (Linux only), and "pnpm" (with Node) for a
#                    build with --all-features
#   APT_PACKAGES     extra apt packages on Linux (libssl-dev + pkg-config always)
#   BREW_PACKAGES    Homebrew packages on macOS
#
# Runs on Linux, macOS and Windows (Git Bash) hosted agents, so it sticks to
# bash 3.2 (macOS's /bin/bash).

# lib.sh is checked on its own; shellcheck only follows sources with -x.
# shellcheck disable=SC1091
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

NEXTEST_VERSION=0.9.146
NEXTEST_LINUX_SHA256=682c21b777c333e96fd532e114d3a5a894e0729ab88d94c0a9f20f8419695428
NEXTEST_MACOS_SHA256=39785160b3c2f6ed9a765049cf4fa79f3b39aa02eb7598a5a0e2a1a0b9ffb9a8
NEXTEST_WINDOWS_SHA256=809b01f2c94d031ab6cf5f4d4a4f477c8f51b69c96ab3cb2fe4db7ecb222d0d3
CARGO_DENY_VERSION=0.20.2
CARGO_DENY_SHA256=9f12ed4c49936e09b48bf862b595cde2fe64fcbd9d74dfacac6131ca824c8d5f
# Buildkite Test Engine's client, which splits test steps (nextest-bktec.py).
BKTEC_VERSION=3.1.0
BKTEC_LINUX_SHA256=05d1007c40afce8a58d73128c9725d7a1da05a084d34496ef6550e6c7d9ad03f
BKTEC_MACOS_SHA256=b4cc70f051862144bf656e565e8b6dec6af2b98f3ebfe4c24a5feb5aa317b8cf
# CodSpeed's runner, and the cargo subcommand that builds benchmarks for it.
# The latter's version must match codspeed-criterion-compat's in Cargo.lock.
CODSPEED_VERSION=5.8.3
CODSPEED_SHA256=e0d80dd1e494946ad28fca1e028c54d7104ef2538258bdbb4671ebfcab79b137
CARGO_CODSPEED_VERSION=6.2.0
CARGO_CODSPEED_SHA256=3b1863f95f05e5285c01e23d078fdc22eee3479e0e39a57e129cd22bdbf26c4f
# The ai-harness feature builds atuin's agent plugin (integrations/ai-harness)
# from crates/atuin/build.rs with pnpm, which runs on Node.
NODE_VERSION=24.22.3
NODE_LINUX_SHA256=061ec3e3062115705b56b51fa9cc330ab50d34b6969387d4e4b1a50c6809acc2
NODE_MACOS_SHA256=ff6e17d4874b76d272212b908cc020d6e815fba5a6c7eaaa06add725840307fd
NODE_WINDOWS_SHA256=e612af99f626ab415ea225af6bce5c971feb448cb5cae250bb1c3fa50c5f7d9f
# The pnpm of mono's CI image (ci/containers/Dockerfile).
PNPM_VERSION=12.6.0

echo "--- :rust: Toolchain"
export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup"
export PATH="$CARGO_HOME/bin:$PATH"
export CARGO_TERM_COLOR=always CARGO_INCREMENTAL=0

case "$(uname -s)" in
  Linux)
    # shellcheck disable=SC2086 # word-split the package list
    apt_install libssl-dev pkg-config ${APT_PACKAGES:-}
    nextest_asset=x86_64-unknown-linux-gnu nextest_sha256=$NEXTEST_LINUX_SHA256
    bktec_asset=linux_amd64 bktec_sha256=$BKTEC_LINUX_SHA256
    node_asset=linux-x64 node_sha256=$NODE_LINUX_SHA256
    ;;
  Darwin)
    if [ -n "${BREW_PACKAGES:-}" ]; then
      # shellcheck disable=SC2086 # word-split the package list
      HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 brew install $BREW_PACKAGES
    fi
    nextest_asset=universal-apple-darwin nextest_sha256=$NEXTEST_MACOS_SHA256
    bktec_asset=darwin_arm64 bktec_sha256=$BKTEC_MACOS_SHA256
    node_asset=darwin-arm64 node_sha256=$NODE_MACOS_SHA256
    ;;
  MINGW* | MSYS*)
    # The image ships rustup and Visual Studio's build tools.
    nextest_asset=x86_64-pc-windows-msvc nextest_sha256=$NEXTEST_WINDOWS_SHA256
    node_asset=win-x64 node_sha256=$NODE_WINDOWS_SHA256
    ;;
  *)
    echo "Unsupported OS: $(uname -s)"
    return 1
    ;;
esac

if [ "${RUST_TOOLCHAIN:-}" != none ]; then
  if ! command -v rustup >/dev/null; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
      sh -s -- -y --no-modify-path --profile minimal --default-toolchain none
  fi
  if [ -n "${RUST_TOOLCHAIN:-}" ]; then
    rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal
    export RUSTUP_TOOLCHAIN="$RUST_TOOLCHAIN"
  else
    # The channel pinned in rust-toolchain.toml. Named explicitly: a bare
    # `rustup toolchain install` needs rustup 1.28+, and hosted images may
    # ship an older one.
    channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
    rustup toolchain install "$channel" --profile minimal
  fi
  for component in ${RUST_COMPONENTS:-}; do
    rustup component add "$component"
  done
fi

# rustup may come preinstalled from elsewhere (a system package, the image),
# in which case nothing has created $CARGO_HOME/bin yet.
mkdir -p "$CARGO_HOME/bin"
for tool in ${CARGO_TOOLS:-}; do
  case "$tool" in
    nextest)
      fetch_verified "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${NEXTEST_VERSION}/cargo-nextest-${NEXTEST_VERSION}-${nextest_asset}.tar.gz" \
        "$nextest_sha256" /tmp/nextest.tgz
      tar -xzf /tmp/nextest.tgz -C "$CARGO_HOME/bin"
      ;;
    deny)
      fetch_verified "https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}/cargo-deny-${CARGO_DENY_VERSION}-x86_64-unknown-linux-musl.tar.gz" \
        "$CARGO_DENY_SHA256" /tmp/cargo-deny.tgz
      tar -xzf /tmp/cargo-deny.tgz -C /tmp
      mv "/tmp/cargo-deny-${CARGO_DENY_VERSION}-x86_64-unknown-linux-musl/cargo-deny" "$CARGO_HOME/bin/"
      ;;
    bktec)
      fetch_verified "https://github.com/buildkite/test-engine-client/releases/download/v${BKTEC_VERSION}/bktec_${BKTEC_VERSION}_${bktec_asset}" \
        "$bktec_sha256" "$CARGO_HOME/bin/bktec"
      chmod +x "$CARGO_HOME/bin/bktec"
      ;;
    codspeed)
      codspeed_dir="codspeed-runner-x86_64-unknown-linux-musl"
      fetch_verified "https://github.com/CodSpeedHQ/codspeed/releases/download/v${CODSPEED_VERSION}/${codspeed_dir}.tar.gz" \
        "$CODSPEED_SHA256" /tmp/codspeed.tgz
      tar -xzf /tmp/codspeed.tgz -C /tmp
      mv "/tmp/${codspeed_dir}/codspeed" "$CARGO_HOME/bin/"
      fetch_verified "https://github.com/CodSpeedHQ/codspeed-rust/releases/download/v${CARGO_CODSPEED_VERSION}/cargo-codspeed-x86_64-unknown-linux-musl" \
        "$CARGO_CODSPEED_SHA256" "$CARGO_HOME/bin/cargo-codspeed"
      chmod +x "$CARGO_HOME/bin/cargo-codspeed"
      # The runner starts Valgrind through `setarch --addr-no-randomize`, which the
      # seccomp filter of the hosted agents' container blocks. Valgrind lays out
      # the memory of the benchmarks itself, so the counts are the same without it.
      if ! setarch "$(uname -m)" --addr-no-randomize true 2>/dev/null; then
        printf '%s\n' '#!/bin/sh' 'shift 2' 'exec "$@"' >"$TOOLS_BIN/setarch"
        chmod +x "$TOOLS_BIN/setarch"
      fi
      ;;
    pnpm)
      node_dir="$HOME/node-v${NODE_VERSION}-${node_asset}"
      node_url="https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-${node_asset}"
      # npm puts what it installs globally beside node.exe on Windows, and
      # in bin/ elsewhere.
      if [ "$node_asset" = win-x64 ]; then
        fetch_verified "$node_url.zip" "$node_sha256" /tmp/node.zip
        unzip -q -o /tmp/node.zip -d "$HOME"
        export PATH="$node_dir:$PATH"
      else
        fetch_verified "$node_url.tar.gz" "$node_sha256" /tmp/node.tgz
        tar -xzf /tmp/node.tgz -C "$HOME"
        export PATH="$node_dir/bin:$PATH"
      fi
      npm install --global --no-fund --no-audit "pnpm@${PNPM_VERSION}"
      ;;
    *)
      echo "Unknown CARGO_TOOLS entry: $tool"
      return 1
      ;;
  esac
done

if [ "${RUST_TOOLCHAIN:-}" != none ]; then
  rustc --version
  cargo --version
fi
