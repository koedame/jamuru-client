#!/usr/bin/env bash
set -euo pipefail

usage="usage: $0 <tag> <cask token> <cask.rb> <tap checkout>"
tag=${1:?$usage}
token=${2:?$usage}
cask=${3:?$usage}
tap=${4:?$usage}

newer=$("$(dirname "$0")/newer-release.sh" "$tag")
if [ -n "$newer" ]; then
  echo "$newer is already published; not writing the cask of $tag"
  exit 0
fi

mkdir -p "$tap/Casks"
cp "$cask" "$tap/Casks/$token.rb"
git -C "$tap" add "Casks/$token.rb"
git -C "$tap" commit --allow-empty -m "Update $token cask to ${tag#v}"
git -C "$tap" push
