#!/usr/bin/env bash
# Everything that must pass before merging to main. Run on each OS you changed code for.
set -euo pipefail
cd "$(dirname "$0")/.."
# The BSD ports build offline from their own crate lists, so those must name exactly what Cargo.lock does.
locked=$(awk -F'"' '/^name = /{n=$2} /^version = /{v=$2} /^source = "registry/{print n "-" v}' Cargo.lock | LC_ALL=C sort)
diff <(echo "$locked") <(awk '!/^#/{for (i = 1; i <= NF; i++) if ($i != "\\" && $i != "CARGO_CRATES=") print $i}' packaging/freebsd/Makefile.crates | LC_ALL=C sort) \
  || { echo "packaging/freebsd/Makefile.crates does not match Cargo.lock: regenerate it (docs/PACKAGING.md)" >&2; exit 1; }
diff <(echo "$locked") <(awk '/^MODCARGO_CRATES/{print $3 "-" $4}' packaging/openbsd/crates.inc | LC_ALL=C sort) \
  || { echo "packaging/openbsd/crates.inc does not match Cargo.lock: regenerate it (docs/PACKAGING.md)" >&2; exit 1; }
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
# The code only Overdesk Pro turns on: its own build does not lint or test it.
cargo clippy --locked -p overdeskd --all-targets --features pro-clipboard,pro-typing -- -D warnings
cargo test --locked -p overdeskd --features pro-clipboard,pro-typing
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps
command -v cargo-deny >/dev/null || { echo "cargo-deny is not installed (cargo install cargo-deny): advisories and licences NOT checked" >&2; exit 1; }
cargo deny check
echo "All checks passed."
