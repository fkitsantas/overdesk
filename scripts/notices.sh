#!/usr/bin/env bash
# Writes third-party notices: the licences of the crates built into one app, then the embedded Inter font's.
# Used by the packaging scripts of both repos and the AUR recipe; the BSD ports install only the font's licence.
# Usage: notices.sh <repo root with about.toml> <app crate dir> <output file> [more cargo-about arguments,
# e.g. --target aarch64-apple-ios, which replaces about.toml's targets]
set -euo pipefail
OPEN=$(cd "$(dirname "$0")/.." && pwd)
root=$1 crate=$2 out=$3
shift 3
cargo about --version >/dev/null 2>&1 ||
  { echo "Release refused: needs cargo install --locked cargo-about --features cli" >&2; exit 1; }
mkdir -p "$(dirname "$out")"
log=$(cargo about generate --locked --fail -c "$root/about.toml" -m "$crate/Cargo.toml" -o "$out" "$@" "$OPEN/about.hbs" 2>&1) ||
  { echo "$log" >&2; exit 1; }
[ -z "$log" ] || echo "$log" >&2
# A changed licence file is only a warning to cargo-about, which then drops that file's copyright lines.
case $log in *"checksum mismatch"*)
  echo "Release refused: a licence file changed; update its checksum in $root/about.toml" >&2
  exit 1 ;;
esac
{
  printf '\n================================================================================\nInter font\n\n'
  cat "$OPEN/assets/fonts/Inter-LICENSE.txt"
} >>"$out"
