#!/usr/bin/env bash
# Enforce the one unsafe_code exception (AGENTS.md):
#   1. no file under crates/ mentions unsafe_code, except clip/concealed.rs;
#   2. every crates/*/Cargo.toml inherits workspace lints ([lints] workspace = true);
#   3. root Cargo.toml sets unsafe_code = "deny" and nothing else touches it;
#   4. .cargo/ (rustflags) does not mention unsafe_code.
# Usage: scripts/unsafe-guard.sh [repo-root]   (default: this repo)
# Portable: bash, grep, awk, tr (macOS, Linux, Git Bash on Windows); CRLF
# files are read as LF.
set -euo pipefail
root=${1:-"$(dirname "$0")/.."}
cd "$root"

exception='crates/nest-core/src/clip/concealed.rs'
# Lint names: match `_` or `-`, any case.
pattern='unsafe[-_]code'
fail=0
complain() {
  echo "unsafe guard: $*" >&2
  fail=1
}

# 1. Any mention (attribute, cfg_attr, expect/warn/allow, Cargo [lints], build.rs, ...).
hits=$(grep -rliE --exclude-dir=target "$pattern" crates | grep -vxF "$exception" || true)
if [ -n "$hits" ]; then
  complain "unsafe_code may only be mentioned in $exception; found in:"
  echo "$hits" >&2
fi

# 2. Every member crate inherits workspace lints.
for manifest in crates/*/Cargo.toml; do
  if ! awk '
    { sub(/\r$/, "") }
    /^[[:space:]]*\[/ { in_lints = ($0 ~ /^[[:space:]]*\[lints\][[:space:]]*(#.*)?$/) ; next }
    in_lints && /^[[:space:]]*workspace[[:space:]]*=[[:space:]]*true[[:space:]]*(#.*)?$/ { ok = 1 }
    END { exit !ok }
  ' "$manifest"; then
    complain "$manifest must contain [lints] with workspace = true"
  fi
done

# 3. Root manifest: exactly one non-comment mention, and it is the deny.
root_hits=$(tr -d '\r' < Cargo.toml | grep -iE "$pattern" | grep -vE '^[[:space:]]*#' || true)
if [ "$root_hits" != 'unsafe_code = "deny"' ]; then
  complain "root Cargo.toml must set exactly unsafe_code = \"deny\" in [workspace.lints.rust]; found:"
  echo "${root_hits:-<nothing>}" >&2
fi

# 4. No rustflags override.
if [ -d .cargo ] && grep -rqiE "$pattern" .cargo; then
  complain ".cargo/ must not mention unsafe_code (rustflags would override the lint)"
fi

exit "$fail"
