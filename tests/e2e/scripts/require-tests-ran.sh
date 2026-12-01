#!/usr/bin/env bash
# Fail unless a `cargo test` log shows at least N tests that ran and passed.
#
# `cargo test` exits 0 when a name filter matches nothing, so a filter that
# drifts away from the real test names turns a job green without running
# anything. Run the tests with `| tee <log>` and check the log with this.
#
# Usage: require-tests-ran.sh <log-file> <minimum-count>
set -euo pipefail

log="${1:?usage: require-tests-ran.sh <log-file> <minimum-count>}"
minimum="${2:?usage: require-tests-ran.sh <log-file> <minimum-count>}"

ran=$(grep -cE '^test .* \.\.\. ok$' "$log" || true)
if [ "$ran" -lt "$minimum" ]; then
  echo "::error::expected at least $minimum passing tests, but only $ran ran. The test name filter probably matches nothing." >&2
  exit 1
fi
echo "$ran passing tests ran (at least $minimum required)"
