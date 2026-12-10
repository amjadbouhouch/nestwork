#!/usr/bin/env bash
# Tests for check-pins.sh on fixture files (no network, no cargo).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
t="$(mktemp -d)"; trap 'rm -rf "$t"' EXIT
fails=0
root() { printf 'ray-proto = { git = "https://github.com/rayfish/rayfish", tag = "%s" }\n' "$1" > "$t/root.toml"; }
android() { printf 'ray-mobile = { git = "https://github.com/rayfish/rayfish", tag = "%s" }\n\n[patch.crates-io]\n# why\niroh = { git = "x", rev = "%s" }\n' "$1" "$2" > "$t/android.toml"; }
rayfish() { printf '[workspace]\n\n[patch.crates-io]\n# other comment\niroh = { git = "x", rev = "%s" }\n\n[profile.x]\n' "$1" > "$t/rayfish.toml"; }
expect() { # <0|1> <name>
  if "$here/check-pins.sh" "$t/root.toml" "$t/android.toml" "$t/rayfish.toml" >/dev/null 2>&1; then got=0; else got=1; fi
  if [[ "$got" != "$1" ]]; then echo "FAIL: $2 (exit $got)"; fails=$((fails+1)); else echo "ok: $2"; fi
}
root v1; android v1 aaa; rayfish aaa; expect 0 "same tag, same patches (comments ignored)"
root v2; android v1 aaa; rayfish aaa; expect 1 "tags differ"
root v1; android v1 aaa; rayfish bbb; expect 1 "patch rev differs"
root v1; android v1 aaa; printf '[workspace]\n' > "$t/rayfish.toml"; expect 1 "Rayfish has no patch block"
printf 'nothing\n' > "$t/root.toml"; android v1 aaa; rayfish aaa; expect 1 "ray-proto tag missing"
[[ $fails -eq 0 ]] || exit 1
