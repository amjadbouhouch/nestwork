#!/usr/bin/env bash
# Fails when the Android Rust pins drift from the desktop ones (docs/android-plan.md §3.1):
#   1. ray-mobile's git tag (android/rust/Cargo.toml) = ray-proto's (root Cargo.toml);
#   2. our [patch.crates-io] block = Rayfish's own at that tag (a git dependency
#      does not carry its [patch] section, so we copy it and must keep it equal).
# Usage: android/check-pins.sh [root Cargo.toml] [android Cargo.toml] [rayfish Cargo.toml]
# Without the third argument the Rayfish manifest is found with `cargo metadata`.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root_toml="${1:-$here/../Cargo.toml}"
android_toml="${2:-$here/rust/Cargo.toml}"
rayfish_toml="${3:-}"

tag_of() { # <file> <crate>
  sed -n "s/^$2 = { git = \"https:\/\/github.com\/rayfish\/rayfish\", tag = \"\([^\"]*\)\".*/\1/p" "$1"
}
proto_tag="$(tag_of "$root_toml" ray-proto)"
mobile_tag="$(tag_of "$android_toml" ray-mobile)"
if [[ -z "$proto_tag" || -z "$mobile_tag" ]]; then
  echo "check-pins: could not read the ray-proto/ray-mobile tags" >&2; exit 1
fi
if [[ "$proto_tag" != "$mobile_tag" ]]; then
  echo "check-pins: ray-mobile tag $mobile_tag != ray-proto tag $proto_tag; bump them together" >&2; exit 1
fi

if [[ -z "$rayfish_toml" ]]; then
  rayfish_toml="$(cargo metadata --locked --format-version 1 --manifest-path "$android_toml" \
    | python3 -c 'import json,sys,os
pkgs=json.load(sys.stdin)["packages"]
m=[p["manifest_path"] for p in pkgs if p["name"]=="ray-mobile"]
print(os.path.join(os.path.dirname(os.path.dirname(m[0])),"Cargo.toml"))')"
fi
patch_block() { # [patch.crates-io] up to the next [section] or EOF, comments and blank lines dropped
  awk '/^\[patch\.crates-io\]/{on=1; print; next} /^\[/{on=0} on' "$1" | grep -v '^\s*#' | grep -v '^\s*$' || true
}
ours="$(patch_block "$android_toml")"
theirs="$(patch_block "$rayfish_toml")"
if [[ -z "$theirs" ]]; then
  echo "check-pins: no [patch.crates-io] in $rayfish_toml" >&2; exit 1
fi
if [[ "$ours" != "$theirs" ]]; then
  echo "check-pins: android/rust/Cargo.toml [patch.crates-io] differs from Rayfish $proto_tag:" >&2
  diff <(echo "$theirs") <(echo "$ours") >&2 || true
  exit 1
fi
echo "check-pins: ok (Rayfish $proto_tag)"
