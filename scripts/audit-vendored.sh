#!/usr/bin/env bash
set -euo pipefail

vendor="${1:-vendor}"
lock="$(mktemp)"
trap 'rm -f "$lock"' EXIT

echo 'version = 3' >>"$lock"
for manifest in "$vendor"/*/Cargo.toml; do
  name="$(sed -n '/^name = "/{s/^name = "\(.*\)"$/\1/p;q}' "$manifest")"
  version="$(sed -n '/^version = "/{s/^version = "\(.*\)"$/\1/p;q}' "$manifest")"
  printf '\n[[package]]\nname = "%s"\nversion = "%s"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n' \
    "${name:?no package name in $manifest}" "${version:?no version in $manifest}" >>"$lock"
  echo "auditing $name $version ($manifest)"
done
cargo audit --file "$lock"
