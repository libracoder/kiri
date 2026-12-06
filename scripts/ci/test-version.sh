#!/bin/sh
# A build that isn't a release bumps the patch version of the currently
# published release from the update feed (0.3.0 -> 0.3.1), then appends
# -rc.<run> (0.3.1-rc.42), so it never stamps an already-shipped version,
# sorts between 0.3.0 and 0.3.1, and is recognised as a test build
# (ui/mod.rs, kiri-win). Releases take theirs from the tag instead.
#   scripts/ci/test-version.sh
set -eu
last=$(curl -fsS --max-time 20 -A kiri-ci "${KIRI_LATEST_URL:-https://download.runkiri.com/latest.json}" | grep -Eo '"version":[[:space:]]*"[0-9]+\.[0-9]+\.[0-9]+"' | head -1 | sed -n 's/.*"\([0-9]*\.[0-9]*\.[0-9]*\)".*/\1/p' || true)
if [ -n "$last" ]; then
  next=$(printf '%s\n' "$last" | awk -F. '{printf "%d.%d.%d", $1, $2, $3 + 1}')
else
  next=0.0.1
fi
v="${next}-rc.${GITHUB_RUN_NUMBER:-0}"
perl -pi -e 's/^version = "[^"]*"/version = "'"$v"'"/ && ($done = 1) unless $done' Cargo.toml
grep -m1 '^version = ' Cargo.toml
