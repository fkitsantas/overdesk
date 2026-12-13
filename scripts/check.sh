#!/usr/bin/env bash
# Everything that must pass before merging to main. Run on each OS you changed code for.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps
command -v cargo-deny >/dev/null || { echo "cargo-deny is not installed (cargo install cargo-deny): advisories and licences NOT checked" >&2; exit 1; }
cargo deny check
echo "All checks passed."
