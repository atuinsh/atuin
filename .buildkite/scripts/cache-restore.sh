#!/usr/bin/env bash
# `buildkite-agent cache restore "$@"`, noting which caches didn't restore
# main's (or this branch's) exact entry: a miss, or a fallback to an older
# entry, as when a branch changes Cargo.lock, the toolchain or a cache
# version. cache-save.sh saves those on branches.
set -euo pipefail

log=$(mktemp)
status=0
buildkite-agent cache restore "$@" 2>&1 | tee "$log" || status=$?

# The agent logs each cache's name, then its outcome:
#   ... INFO   Restoring cache: target
#   Cache restored using exact key target-... from pipeline=..., branch=...
#   Cache restored using fallback key target-... from ...   (older entry)
#   Cache miss
# (with colour codes, stripped first). The outcome line doesn't name the
# cache, so the name comes from the line before it. If this format ever
# changes, nothing is recorded and branches just don't save, as before.
esc=$(printf '\033')
sed -E "s/${esc}\[[0-9;]*m//g" "$log" | awk '
  /Restoring cache: / { name = $NF }
  /Cache restored using fallback key / || /Cache miss/ { print name }
' >>"${TMPDIR:-/tmp}/cache-inexact"
rm -f "$log"
exit "$status"
