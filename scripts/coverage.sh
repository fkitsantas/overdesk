#!/usr/bin/env bash
# Line coverage of the workspace's tests on this OS; fails under COVERAGE_FLOOR (97). Needs cargo-llvm-cov
# (`cargo install cargo-llvm-cov`, `rustup component add llvm-tools-preview`). Files no test can run are
# listed, with the reason, in coverage-exclude.txt. Arguments go to cargo llvm-cov. A whole-workspace run also
# runs the `#[ignore]`d tests that announce on the LAN (the discovery tests and the overdeskd CLI and controller tests), so it
# needs a host on one.
set -euo pipefail
# The Keychain and Secret Service tests write to the real login keyring only when told to.
export OVERDESK_REAL_KEYCHAIN=1
cd "$(dirname "$0")/.."
ignore=$(grep -v '^[[:space:]]*#' coverage-exclude.txt | awk 'NF{print $1}' | paste -sd'|' - || true)
# The Keychain helper test runs this example from the coverage build's examples folder.
if [[ "$(uname)" == Darwin ]]; then CARGO_TARGET_DIR=target/llvm-cov-target cargo build -q -p overdesk-net --example keychain_parent; fi
# Arguments choose the crates (e.g. -p overdesk-net); none means the whole workspace.
scope=(--workspace); [[ $# -gt 0 ]] && scope=()
cargo llvm-cov clean --workspace
cargo llvm-cov ${scope[@]+"${scope[@]}"} --no-report "$@"
# COVERAGE_LAN=1 runs them with crate arguments too (CI passes --workspace).
if [[ $# -eq 0 || "${COVERAGE_LAN:-}" == 1 ]]; then
  cargo llvm-cov -p overdesk-net --lib --no-report -- --ignored discovery::
  cargo llvm-cov -p overdesk-net --lib --no-report -- --ignored transport::node::
  if [[ "$(uname)" == Darwin ]]; then cargo llvm-cov -p overdesk-net --lib --no-report -- --ignored store::keystore:: store::tests::identity_survives_restart; fi
  if [[ "$(uname)" == Linux ]]; then cargo llvm-cov -p overdesk-net --lib --no-report -- --ignored store::tests::the_secret_service; fi
  cargo llvm-cov -p overdeskd --test cli --no-report -- --ignored
  cargo llvm-cov -p overdeskd --test controller --no-report -- --ignored
fi
cargo llvm-cov report --show-missing-lines --ignore-filename-regex "${ignore:-^$}" --fail-under-lines "${COVERAGE_FLOOR:-97}"
