# Shared helpers, sourced (not executed) by toolchain.sh and by the steps
# that don't need Rust. Runs on Linux and macOS hosted agents, so it sticks
# to bash 3.2 (macOS's /bin/bash).

# Runs a command under its own collapsible log group. Buildkite groups all
# output after a `--- title` line until the next one; on failure `^^^ +++`
# expands the group so the error is visible.
section() {
  local title=$1
  shift
  echo "--- $title"
  "$@" && return 0
  local status=$?
  echo "^^^ +++"
  return "$status"
}

run_affected_tests() {
  local filter
  filter=$(python3 .buildkite/scripts/test-filter.py) || return 1
  if [ "$filter" = 'none()' ]; then
    echo "The pull request only changes documentation. Skipping the Rust tests."
    return 0
  fi
  cargo nextest run "$@" -E "$filter"
}

verify_sha256() { # <sha256> <file>
  if command -v sha256sum >/dev/null; then
    echo "$1  $2" | sha256sum -c -
  else
    echo "$1  $2" | shasum -a 256 -c -
  fi
}

# What fetch_verified downloaded, by checksum. The `downloads` cache keeps it
# between builds, so GitHub's rate limits only bite when a pinned version
# changes, and then only until main has cached the new one.
DOWNLOADS_DIR="$HOME/.cache/downloads"
mkdir -p "$DOWNLOADS_DIR"

fetch_verified() { # <url> <sha256> <file>
  if [ -f "$DOWNLOADS_DIR/$2" ] && verify_sha256 "$2" "$DOWNLOADS_DIR/$2" >/dev/null 2>&1; then
    cp "$DOWNLOADS_DIR/$2" "$3"
    return
  fi
  # Explicit returns: `section` runs this on the left of &&, where set -e is off.
  curl -fsSL --retry 5 --retry-all-errors -o "$3" "$1" || return
  verify_sha256 "$2" "$3" || return
  cp "$3" "$DOWNLOADS_DIR/$2"
}

# Downloaded .debs, kept by the `apt_debs` cache so later jobs can install
# them with dpkg instead of paying ~5s for `apt-get update` + download.
APT_DEBS_DIR="$HOME/.cache/apt-debs"
mkdir -p "$APT_DEBS_DIR/partial"

# Installs whichever of the given apt packages are missing (Linux only).
apt_install() {
  local sudo="" missing="" pkg
  [ "$(id -u)" -eq 0 ] || sudo=sudo
  for pkg in "$@"; do
    dpkg -s "$pkg" >/dev/null 2>&1 || missing="$missing $pkg"
  done
  [ -n "$missing" ] || return 0
  # Fast path: the .debs a previous job downloaded. --refuse-downgrade makes
  # a newer base image fall through to apt rather than downgrade its
  # packages to the cached versions. The cache is saved once per step, so it
  # can predate a package the step added since: dpkg would then succeed
  # without it, hence checking every requested package afterwards.
  if ls "$APT_DEBS_DIR"/*.deb >/dev/null 2>&1 &&
    $sudo dpkg -i --refuse-downgrade "$APT_DEBS_DIR"/*.deb >/dev/null; then
    local still_missing=""
    for pkg in "$@"; do
      dpkg -s "$pkg" >/dev/null 2>&1 || still_missing="$still_missing $pkg"
    done
    if [ -z "$still_missing" ]; then
      echo "Installed$missing from cached .debs"
      return 0
    fi
    echo "Cached .debs lack$still_missing; installing with apt"
  fi
  # Download into APT_DEBS_DIR (not /var/cache/apt/archives, which images
  # often clean after every install) so they can be cached. The download runs
  # as root (Sandbox::User): APT_DEBS_DIR is under root's home, which the
  # _apt user can't write, and apt warns before falling back to root anyway.
  local apt_get="$sudo env DEBIAN_FRONTEND=noninteractive apt-get -y -qq --no-install-recommends"
  apt_get="$apt_get -o Dir::Cache::archives=$APT_DEBS_DIR -o APT::Keep-Downloaded-Packages=true"
  apt_get="$apt_get -o APT::Sandbox::User=root"
  $sudo apt-get update -qq
  # Repair what a failed dpkg fast path left half-configured. For example, a
  # cached libssl-dev depends on exactly the libssl3t64 that was current when
  # it was cached, and a newer image has a newer libssl3t64. apt refuses to
  # install more packages until the half-configured ones are repaired, and it
  # repairs them only when -f comes without a package list.
  $apt_get install -f
  # shellcheck disable=SC2086 # word-split the package list
  $apt_get install $missing
}

# bktec uploads test results to Test Engine, for splitting later builds'
# tests by timing, from main builds only: those are the timings to plan
# with, and the suite's OIDC policy only lets main builds upload anyway.
test_engine_uploads_on_main() {
  if [ "${BUILDKITE_BRANCH:-}" = "${BUILDKITE_PIPELINE_DEFAULT_BRANCH:-}" ]; then
    export BUILDKITE_TEST_ENGINE_UPLOAD_RESULTS=true
  fi
}

# Prebuilt tools not tied to Rust go here.
TOOLS_BIN="$HOME/.local/bin"
mkdir -p "$TOOLS_BIN"
export PATH="$TOOLS_BIN:$PATH"

SHELLCHECK_VERSION=0.11.0
SHELLCHECK_SHA256=b7af85e41cc99489dcc21d66c6d5f3685138f06d34651e6d34b42ec6d54fe6f6
VALE_VERSION=3.15.2
VALE_SHA256=fc72e64454d6bd7af91905d4faebbf411bae3eec17bb572f4101311212bc0d9e
# The same release for the other platforms, which only devenv.nix installs.
# shellcheck disable=SC2034
VALE_LINUX_ARM64_SHA256=e8240a3304e2c07b0476d30423f241a80296865cf6d2b78b128fb7e4e14cbb69
# shellcheck disable=SC2034
VALE_MACOS_X86_64_SHA256=5d56b292f1612758f6d9e8d735dd739aec4e475830d0ba8c1e0ef7d8f08fa198
# shellcheck disable=SC2034
VALE_MACOS_ARM64_SHA256=d3f613ff9226935ace08895fc8557206f309cdbd3a81881d86b6ab5b8b408757
CODESPELL_VERSION=2.4.3
NIX_INSTALLER_VERSION=3.22.5
NIX_INSTALLER_LINUX_X86_64_SHA256=9432d40ec1d0d4ebb6284848cc389bdb1bbf7aeb5c1cea11e7efc9daf0a1ec82
NIX_INSTALLER_LINUX_ARM64_SHA256=71cabad624d6cace0beecc44961494c0821bc8b874d63f3c27d816778df83e5c
NIX_INSTALLER_MACOS_ARM64_SHA256=dcb012a7978902fd8d875bec72053f34b7c733ae317b26b27777b241d43c441e
BETAMAX_VERSION=0.3.1
BETAMAX_SHA256=3e8cd7639242b69c2a9c35273072a94a06039b8319fc34fc0649689a741da6b1

install_shellcheck() {
  fetch_verified "https://github.com/koalaman/shellcheck/releases/download/v${SHELLCHECK_VERSION}/shellcheck-v${SHELLCHECK_VERSION}.linux.x86_64.tar.gz" \
    "$SHELLCHECK_SHA256" /tmp/shellcheck.tgz
  tar -xzf /tmp/shellcheck.tgz -C /tmp
  mv "/tmp/shellcheck-v${SHELLCHECK_VERSION}/shellcheck" "$TOOLS_BIN/"
  shellcheck --version | sed -n 2p
}

# Its Linux build needs glibc 2.43, which mono's CI image (Ubuntu 26.04) has
# and the hosted image doesn't.
install_betamax() {
  fetch_verified "https://github.com/joshka/betamax/releases/download/betamax-v${BETAMAX_VERSION}/betamax-${BETAMAX_VERSION}-x86_64-unknown-linux-gnu.tgz" \
    "$BETAMAX_SHA256" /tmp/betamax.tgz
  tar -xzf /tmp/betamax.tgz -C "$TOOLS_BIN" betamax
  betamax --version
}

install_vale() {
  fetch_verified "https://github.com/errata-ai/vale/releases/download/v${VALE_VERSION}/vale_${VALE_VERSION}_Linux_64-bit.tar.gz" \
    "$VALE_SHA256" /tmp/vale.tgz
  tar -xzf /tmp/vale.tgz -C "$TOOLS_BIN" vale
  vale --version
}

# In its own venv: Ubuntu's system Python refuses `pip install` (PEP 668).
install_codespell() {
  if ! python3 -m venv /tmp/codespell 2>/dev/null; then
    apt_install python3-venv
    python3 -m venv /tmp/codespell
  fi
  /tmp/codespell/bin/pip install --quiet "codespell==${CODESPELL_VERSION}"
  ln -sf /tmp/codespell/bin/codespell "$TOOLS_BIN/codespell"
  codespell --version
}

# Upstream Nix (what cachix/install-nix-action installs). On Linux it is
# root-only with no daemon (`--init none`), so it doesn't depend on the image
# running systemd. On macOS the installer always sets up a launchd daemon.
# The agent's user is trusted there because `cachix watch-exec` pushes through
# a post-build hook, which the daemon ignores from untrusted users.
install_nix() {
  local sudo="" asset sha256 planner
  [ "$(id -u)" -eq 0 ] || sudo=sudo
  case "$(uname -s) $(uname -m)" in
    "Linux x86_64")
      asset=x86_64-linux sha256=$NIX_INSTALLER_LINUX_X86_64_SHA256
      planner=(linux --init none)
      ;;
    "Linux aarch64")
      asset=aarch64-linux sha256=$NIX_INSTALLER_LINUX_ARM64_SHA256
      planner=(linux --init none)
      ;;
    "Darwin arm64")
      asset=aarch64-darwin sha256=$NIX_INSTALLER_MACOS_ARM64_SHA256
      planner=(macos --extra-conf "extra-trusted-users = $(id -un)")
      ;;
    *)
      echo "Unsupported platform: $(uname -s) $(uname -m)"
      return 1
      ;;
  esac
  fetch_verified "https://github.com/DeterminateSystems/nix-installer/releases/download/v${NIX_INSTALLER_VERSION}/nix-installer-${asset}" \
    "$sha256" /tmp/nix-installer
  chmod +x /tmp/nix-installer
  $sudo /tmp/nix-installer install "${planner[@]}" --no-confirm --prefer-upstream-nix \
    --extra-conf "extra-substituters = https://atuin.cachix.org" \
    --extra-conf "extra-trusted-public-keys = atuin.cachix.org-1:aNJ8IU+udXIYNtrF+LHH8yIzXqgmva4hVnuHq2REgK0="
  export PATH="/nix/var/nix/profiles/default/bin:$PATH"
  # cachix refuses to run without $USER, which the CI container leaves unset.
  export USER="${USER:-$(id -un)}"
  nix --version
}
