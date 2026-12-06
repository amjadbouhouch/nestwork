#!/usr/bin/env bash
# One gate for every change: format, lint, tests. Run from anywhere.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> unsafe_code exception guard"
# Only clip/concealed.rs may lift the workspace `unsafe_code = "deny"` lint.
offenders=$(grep -rln 'allow(unsafe_code)' crates --include='*.rs' \
  | grep -v '^crates/nest-core/src/clip/concealed\.rs$' || true)
if [ -n "$offenders" ]; then
  echo "allow(unsafe_code) is only permitted in crates/nest-core/src/clip/concealed.rs:" >&2
  echo "$offenders" >&2
  exit 1
fi

echo "==> cargo fmt --check"
cargo fmt --all -- --check

echo "==> cargo clippy -D warnings"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> cargo test"
cargo test --workspace

echo "==> all checks passed"
