#!/usr/bin/env bash
# One gate for every change: format, lint, tests. Run from anywhere.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> unsafe_code exception guard"
# Only clip/concealed.rs may lift the workspace `unsafe_code = "deny"` lint.
scripts/unsafe-guard.sh
scripts/unsafe-guard-test.sh

echo "==> release scripts (scripts/release-test.sh)"
scripts/release-test.sh

echo "==> cargo fmt --check"
cargo fmt --all -- --check

echo "==> cargo clippy -D warnings"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> cargo test"
cargo test --workspace

echo "==> all checks passed"
