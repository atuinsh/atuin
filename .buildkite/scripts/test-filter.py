"""Select the tests that a pull request affects. Cargo still builds the whole workspace."""

import json
import os
import subprocess
import sys
from pathlib import Path


def test_filter() -> str:
    env = os.environ
    branch = env.get("BUILDKITE_BRANCH", "")
    base = env.get("BUILDKITE_PULL_REQUEST_BASE_BRANCH")
    if (
        env.get("BUILDKITE_SOURCE") != "webhook"
        or not env.get("BUILDKITE_PULL_REQUEST", "").isdigit()
        or not base
        or not branch
        or branch == env.get("BUILDKITE_PIPELINE_DEFAULT_BRANCH", "main")
        or branch.startswith("land/")
        or env.get("RENDER_DEMOS") == "1"
        or env.get("BUILDKITE_AGENT_APPLY_IF_CHANGED", "true") != "true"
        or env.get("BUILDKITE_GIT_DIFF_BASE")
    ):
        return "all()"

    # Compare the entire PR, including both paths of a move. A change outside
    # atuin/ in the monorepo makes relative_to fail and keeps the full suite.
    ref = f"refs/remotes/origin/{base}"
    diff = ["git", "diff", "--merge-base", "--no-renames", "--no-relative", "--name-only", "-z"]
    paths = subprocess.check_output([*diff, ref, "HEAD", "--"])
    if not paths:
        return "all()"
    root = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip())
    files = [(root / os.fsdecode(p)).relative_to(Path.cwd()) for p in paths.split(b"\0") if p]
    if all(p.parts[0] == "docs" or p == Path("README.md") for p in files):
        return "none()"

    # Manifests, build scripts, fixtures and generated inputs can affect
    # other packages outside Cargo's graph. Only narrow ordinary Rust edits.
    if any(p.suffix != ".rs" or "fixtures" in p.parts for p in files):
        return "all()"
    cargo = ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version=1"]
    metadata = json.loads(subprocess.check_output(cargo))
    packages = {
        Path(p["manifest_path"]).parent.relative_to(Path.cwd()): p["name"]
        for p in metadata["packages"]
    }
    changed = set()
    for path in files:
        package = next((d for d in path.parents if d in packages), None)
        if package is None or path.relative_to(package).parts[0] not in ("src", "tests"):
            return "all()"
        changed.add(packages[package])

    # rdeps includes the package itself and its transitive consumers.
    return " | ".join(f"rdeps(={name})" for name in sorted(changed))


if __name__ == "__main__":
    try:
        selection = test_filter()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"Cannot determine affected packages ({error}), running all tests", file=sys.stderr)
        selection = "all()"
    print(f"Nextest selection: {selection}", file=sys.stderr)
    sys.stdout.write(selection)
