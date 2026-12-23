#!/usr/bin/env bash
# Trims target/ down to third-party dependency artifacts before it's saved to
# the Buildkite cache (the same idea as Swatinem/rust-cache's cleanup):
#
#   * A fresh checkout gives workspace sources new mtimes, so Cargo rebuilds them.
#   * A fallback cache can contain older builds of dependencies the workspace
#     no longer uses.
#   * CI disables incremental builds. Each run regenerates doc/, package/
#     and nextest/.
#   * Cargo rebuilds the final binaries in each profile directory.
#
# Keeps each cache entry to roughly the size of the dependency build.
set -euo pipefail

target=${CARGO_TARGET_DIR:-target}
[ -d "$target" ] || exit 0

before=$(du -sh "$target" | cut -f1)

# Matching is done in Python (already needed to read cargo metadata) so it's
# exact and identical on Linux and macOS: an artifact belongs to the
# workspace only if its name is `<workspace name>-<16 hex hash>`, so e.g. the
# crates.io crate atuin-vt100 survives even though `atuin` is a workspace
# crate.
cargo metadata --no-deps --format-version 1 --offline | python3 -c '
import json, os, re, shutil, sys
from pathlib import Path

target = sys.argv[1]
meta = json.load(sys.stdin)
names = set()
for pkg in meta["packages"]:
    names |= {pkg["name"], pkg["name"].replace("-", "_")}
    names |= {t["name"].replace("-", "_") for t in pkg["targets"]}

artifact = re.compile(r"^(?:lib)?(?P<name>.+?)-(?P<suffix>[0-9a-f]{16})(?:\..*)?$")

def unused_builds(profile_dir):
    # Earlier saves removed every workspace fingerprint. The ones here now
    # are the roots of the builds for each feature set the job used.
    # Cargo records the fingerprints of direct dependencies in each JSON file.
    # The adjacent file holds the matching fingerprint in little-endian hex.
    deps = {}
    builds = {}
    pending = []
    try:
        for path in Path(profile_dir, ".fingerprint").glob("*/*.json"):
            name, _, suffix = path.parent.name.rpartition("-")
            fingerprint = int.from_bytes(bytes.fromhex(path.with_suffix("").read_text()), "little")
            refs = json.loads(path.read_bytes())["deps"]
            deps.setdefault(fingerprint, set()).update(ref[3] for ref in refs)
            builds.setdefault(suffix, set()).add(fingerprint)
            if name in names:
                pending.append(fingerprint)

        used = set()
        while pending:
            fingerprint = pending.pop()
            if fingerprint not in used:
                used.add(fingerprint)
                pending.extend(deps[fingerprint])
    except (OSError, ValueError, TypeError, KeyError, IndexError):
        # Cargo owns this format. Keep the dependencies if it changes or
        # the restored graph is incomplete.
        print(f"Could not read all Cargo fingerprints in {profile_dir}. Keeping dependencies.")
        return set()

    if not used:
        return set()
    return {suffix for suffix, ids in builds.items() if ids.isdisjoint(used)}

def remove(path):
    if os.path.isdir(path) and not os.path.islink(path):
        shutil.rmtree(path)
    else:
        os.remove(path)

for per_run in ("doc", "package", "nextest", "tmp"):
    path = os.path.join(target, per_run)
    if os.path.exists(path):
        remove(path)

for profile in os.listdir(target):
    profile_dir = os.path.join(target, profile)
    if not os.path.isdir(os.path.join(profile_dir, "deps")):
        continue
    unused = unused_builds(profile_dir)
    for per_run in ("incremental", "examples"):
        path = os.path.join(profile_dir, per_run)
        if os.path.exists(path):
            remove(path)
    # Top-level outputs (binaries, .d files) are copies of deps/ artifacts.
    for entry in os.listdir(profile_dir):
        path = os.path.join(profile_dir, entry)
        if os.path.isfile(path) or os.path.islink(path):
            os.remove(path)
    for sub in ("deps", ".fingerprint", "build"):
        sub_dir = os.path.join(profile_dir, sub)
        if not os.path.isdir(sub_dir):
            continue
        for entry in os.listdir(sub_dir):
            match = artifact.match(entry)
            if match and (match.group("name") in names or match.group("suffix") in unused):
                remove(os.path.join(sub_dir, entry))
' "$target"

echo "Pruned $target: $before -> $(du -sh "$target" | cut -f1)"
