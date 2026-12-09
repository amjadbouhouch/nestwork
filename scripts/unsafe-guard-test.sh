#!/usr/bin/env bash
# Self-test of scripts/unsafe-guard.sh: each known bypass, applied to a temp
# copy of the repo, must make the guard fail; the clean copy must pass.
# Usage: scripts/unsafe-guard-test.sh [-v]   (-v prints the guard output per case)
set -euo pipefail
cd "$(dirname "$0")/.."
repo=$PWD
verbose=${1:-}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fresh() {
  rm -rf "$tmp/repo"
  mkdir "$tmp/repo"
  (cd "$repo" && tar cf - --exclude=./target --exclude=./.git .) | (cd "$tmp/repo" && tar xf -)
}

run_guard() { "$repo/scripts/unsafe-guard.sh" "$tmp/repo" 2>&1; }

fresh
# The clean tree holds the three exceptions, each allowing unsafe_code, and passes.
for allowed in crates/nest-core/src/clip/concealed.rs crates/nest-core/src/identity/winacl.rs \
  crates/nest-app/src/menu_switch.rs; do
  if ! grep -qF '#![allow(unsafe_code)]' "$tmp/repo/$allowed"; then
    echo "unsafe guard self-test: $allowed does not allow unsafe_code; update this test" >&2
    exit 1
  fi
done
if ! out=$(run_guard); then
  echo "unsafe guard self-test: clean tree rejected:" >&2
  echo "$out" >&2
  exit 1
fi

failures=0
# name|file (relative to repo)|mode (append|replace)|text
while IFS='|' read -r name file mode text; do
  fresh
  mkdir -p "$(dirname "$tmp/repo/$file")"
  case "$mode" in
    append) printf '%b\n' "$text" >> "$tmp/repo/$file" ;;
    replace) printf '%b\n' "$text" > "$tmp/repo/$file" ;;
  esac
  if out=$(run_guard); then
    echo "unsafe guard self-test: NOT caught: $name" >&2
    failures=1
  elif [ "$verbose" = "-v" ]; then
    echo "--- caught: $name"
    echo "$out"
  fi
done <<'EOF'
plain allow|crates/nest-core/src/files.rs|append|#![allow(unsafe_code)]
allow with spaces|crates/nest-core/src/files.rs|append|#![allow( unsafe_code )]
allow in a list|crates/nest-core/src/files.rs|append|#![allow(unused, unsafe_code)]
expect|crates/nest-cli/src/cmd/status.rs|append|#[expect(unsafe_code)]\nfn f() {}
warn|crates/nest-testkit/src/homes.rs|append|#[warn(unsafe_code)]\nfn f() {}
cfg_attr|crates/nest-core/src/term.rs|append|#![cfg_attr(unix, allow(unsafe_code))]
upper case|crates/nest-core/src/term.rs|append|#![allow(UNSAFE_CODE)]
member [lints.rust]|crates/nest-core/Cargo.toml|append|[lints.rust]\nunsafe_code = "allow"
build.rs flag|crates/nest-core/build.rs|replace|fn main() { println!("cargo:rustc-env=X=unsafe_code"); }
member drops lints table|crates/nest-cli/Cargo.toml|replace|[package]\nname = "nest-cli"\nversion = "0.1.0"
member lints not workspace|crates/nest-testkit/Cargo.toml|replace|[package]\nname = "nest-testkit"\n[lints]\nworkspace = false
root lint relaxed|Cargo.toml|replace|[workspace.lints.rust]\nunsafe_code = "warn"
rustflags override|.cargo/config.toml|append|[build]\nrustflags = ["-A", "unsafe-code"]
sibling of an exception|crates/nest-core/src/identity/acl.rs|append|#![allow(unsafe_code)]
third exception file|crates/nest-core/src/identity/winacl2.rs|replace|#![allow(unsafe_code)]
exception name in another crate|crates/nest-cli/src/identity/winacl.rs|replace|#![allow(unsafe_code)]
exception name in another dir|crates/nest-core/src/winacl.rs|replace|#![allow(unsafe_code)]
sibling of the app exception|crates/nest-app/src/tray.rs|append|#![allow(unsafe_code)]
app exception name in another crate|crates/nest-ui/src/menu_switch.rs|replace|#![allow(unsafe_code)]
EOF

if [ "$failures" -ne 0 ]; then
  exit 1
fi
echo "unsafe guard self-test: all bypasses caught"
