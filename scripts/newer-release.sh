#!/usr/bin/env bash
set -euo pipefail

tag=${1:?usage: $0 <tag>    prints the newest published release of the channel of <tag> that is newer than it; needs gh and a token}
repository=${GITHUB_REPOSITORY:-koedame/jamuru-client}
gh=${GH:-gh}

beta_re='^v[0-9]+\.[0-9]+\.[0-9]+-beta\.[0-9]+$'
stable_re='^v[0-9]+\.[0-9]+\.[0-9]+$'

if printf '%s\n' "$tag" | grep -qE "$beta_re"; then
  channel_re=$beta_re
elif printf '%s\n' "$tag" | grep -qE "$stable_re"; then
  channel_re=$stable_re
else
  exit 0
fi

releases=$("$gh" release list -R "$repository" --exclude-drafts --json tagName -L 1000 --jq '.[].tagName')
newest=$(printf '%s\n' "$releases" | { grep -E "$channel_re" || true; } | sort -V | tail -n 1)

newest_version=${newest#v}
version=${tag#v}
if [ -n "$newest" ] && dpkg --compare-versions "${newest_version/-/\~}" gt "${version/-/\~}"; then
  echo "$newest"
fi
