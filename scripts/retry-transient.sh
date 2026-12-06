#!/usr/bin/env bash
# Runs a command again when it failed because a download failed for a
# reason that passes by itself (a 5xx from a server, a timeout, a dropped
# connection), and not for any other reason.
#
# `cargo tauri build` fetches the NSIS tools of the Windows installer
# inside Tauri, where a failed download cannot be retried from the
# workflow's side. GitHub's download servers answer 504 for a few minutes
# at a time, so a build that fails at that step is run again after a wait.
# Everything the build already compiled is kept, so the second run costs
# the bundling only.
#
# A failure whose output shows none of the transient causes (a compile
# error, a failed check) stops at once: nothing is waited for, and a
# command that succeeds the first time runs exactly as without this script.
#
# Usage: scripts/retry-transient.sh <command> [args...]
# Environment: RETRY_ATTEMPTS (default 4), RETRY_DELAY seconds (default 90)
set -uo pipefail

attempts="${RETRY_ATTEMPTS:-4}"
delay="${RETRY_DELAY:-90}"

transient='http status: 5[0-9][0-9]|returned error: 5[0-9][0-9]|HTTP/[0-9.]+ 5[0-9][0-9]|Gateway Time-?out|timed out|Connection (reset|refused|closed)|Could not resolve host|error sending request|failed to download|failed to fetch'

log=$(mktemp)
trap 'rm -f "$log"' EXIT

attempt=1
while true; do
  "$@" 2>&1 | tee "$log"
  status=${PIPESTATUS[0]}
  [ "$status" -eq 0 ] && exit 0
  if [ "$attempt" -ge "$attempts" ] || ! grep -Eiq "$transient" "$log"; then
    exit "$status"
  fi
  echo "::warning::attempt ${attempt} of ${attempts} failed on a download that may pass by itself; running again in ${delay}s: $*" >&2
  sleep "$delay"
  attempt=$((attempt + 1))
done
