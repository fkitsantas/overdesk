#!/usr/bin/env bash
# Build release + package the Free Overdesk app for the host OS with cargo-packager.
# Needs: cargo install cargo-packager --version 0.11.8 --locked (the tool checks follow what this version downloads);
# cargo install --locked cargo-about --features cli; Linux also curl and cargo install cargo-generate-rpm --locked.
# Output: target/packages/
set -euo pipefail
cd "$(dirname "$0")/.."
# Fails the release if the binary needs anything beyond the OS's own libraries, so an
# installer never asks the user to install a runtime. Allow-list per OS; see docs/PACKAGING.md.
MACOS_MIN=11.0
. scripts/packaging-tools.sh
check_deps() { # <binary>
  local bin=$1 deps bad
  case "$(uname -s)" in
  Darwin)
    deps=$(otool -L "$bin" | tail -n +2 | awk '{print $1}')
    bad=$(grep -Ev '^(/usr/lib/|/System/Library/)' <<<"$deps" || true)
    local minos
    minos=$(vtool -show-build "$bin" | awk '$1 == "minos" {print $2}')
    [ "$minos" = "$MACOS_MIN" ] || bad="$bad"$'\n'"minos $minos, expected $MACOS_MIN"
    ;;
  Linux)
    # glibc and libgcc only; the window-system libraries are dlopen()ed (bundled or declared in packager.json).
    deps=$(readelf -d "$bin" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')
    bad=$(grep -Ev '^(lib(c|m|dl|pthread|rt|util|gcc_s)\.so\.[0-9]+|ld-linux-[a-z0-9_-]+\.so\.[0-9]+)$' <<<"$deps" || true)
    local have max=${MAX_GLIBC:-2.35} # Ubuntu 22.04: build the release there
    have=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -n 1)
    [ "$(printf '%s\n%s\n' "$max" "$have" | sort -V | tail -n 1)" = "$max" ] || bad="$bad"$'\n'"needs glibc $have, baseline is $max"
    ;;
  MINGW* | MSYS* | CYGWIN*)
    # Windows (Git Bash). dumpbin from Visual Studio, else llvm-objdump (rustup component llvm-tools).
    if command -v dumpbin >/dev/null; then deps=$(dumpbin /dependents "$bin")
    elif command -v llvm-objdump >/dev/null; then deps=$(llvm-objdump -p "$bin")
    else echo "check_deps: need dumpbin or llvm-objdump" >&2; return 1; fi
    deps=$(grep -oiE '[a-z0-9_.-]+\.dll' <<<"$deps" | tr 'A-Z' 'a-z' | sort -u)
    # Windows' own DLLs only: never vcruntime140, msvcp140 or the like (crt-static in .cargo/config.toml).
    bad=$(grep -Ev '^(api-ms-win-.*|(kernel32|kernelbase|user32|gdi32|advapi32|shell32|shlwapi|ole32|oleaut32|ntdll|bcrypt|ncrypt|crypt32|secur32|ws2_32|mswsock|iphlpapi|dnsapi|userenv|dwmapi|shcore|comctl32|comdlg32|imm32|winmm|opengl32|propsys|uxtheme|setupapi|cfgmgr32|version|netapi32|rpcrt4|combase|d3d11|d3d12|dxgi|dcomp|d3dcompiler_47|user32|powrprof|wtsapi32|winspool|msimg32|dbghelp|ucrtbase)\.dll)$' <<<"$deps" || true)
    ;;
  *) echo "check_deps: unsupported host $(uname -s)" >&2; return 1 ;;
  esac
  bad=$(grep -v '^$' <<<"$bad" || true)
  if [ -n "$bad" ]; then echo "Release self-check failed for $bin:" >&2; echo "$bad" >&2; return 1; fi
  echo "Release self-check passed: $bin needs only OS libraries."
}
# The binary inside each rpm / pacman tarball is checked again: it is what users get.
check_packaged() { # <dir of packages>
  local f
  tmp=$(mktemp) # global: the EXIT trap runs after this function's locals are gone
  trap 'rm -f "$tmp"' EXIT
  for f in "$1"/*.rpm "$1"/overdesk_*.tar.gz; do
    [ -f "$f" ] || continue
    case $f in # bsdtar (libarchive-tools) reads rpm
    *.rpm) bsdtar -xOf "$f" ./usr/bin/overdesk >"$tmp" ;;
    *) tar -xzOf "$f" --wildcards '*usr/bin/overdesk' >"$tmp" ;;
    esac
    check_deps "$tmp"
  done
}
VERSION=$(cargo pkgid -p overdesk-app | sed 's/.*[#@]//')
# Oldest macOS the code supports: 11.0, the first release for Apple silicon and the default Rust uses for aarch64 macOS. Nothing in the code needs newer; see docs/PACKAGING.md.
export MACOSX_DEPLOYMENT_TARGET=$MACOS_MIN
# Before the long build, so a missing tool or an unaccepted licence fails at once. packager.json ships the file.
scripts/notices.sh . crates/overdesk-app target/THIRD-PARTY-NOTICES.txt
cargo build --release --locked -p overdesk-app
case "$(uname -s)" in Darwin|Linux) EXE="";; MINGW* | MSYS* | CYGWIN*) EXE=.exe;; *) echo "Unsupported host $(uname -s)" >&2; exit 1;; esac
check_deps "$PWD/target/release/overdesk$EXE"
[ "$(uname -s)" != Linux ] || appimage_tools "$(uname -m)"
[ "$(uname -s)" != Darwin ] || dmg_tools
cd crates/overdesk-app
# Version comes from Cargo (workspace-inherited). Config is passed as raw JSON: cargo-packager 0.11.8 fails to load config *files* (it chdirs into the file path).
case "$(uname -s)" in Darwin) FORMATS=app,dmg;; Linux) FORMATS=appimage,deb,pacman;; *) FORMATS=nsis;; esac
cargo packager --release -f "$FORMATS" -c "$(sed "s/^{/{\"version\":\"$VERSION\",/" packager.json)"
# The downloaded tools once more: they ran, and on Windows cargo-packager has only now fetched its own.
case "$(uname -s)" in
Darwin) check_tools "$DMG_TOOLS_DIR" DMG/script/create-dmg ;;
Linux) check_tools "$APPIMAGE_TOOLS_DIR" "${APPIMAGE_TOOLS[@]}" ;;
*) check_tools "$LOCALAPPDATA/.cargo-packager" NSIS/Plugins/x86-unicode/ApplicationID.dll ;; # packed into the installer
esac
# macOS: the bundle must carry the hardened runtime (cargo-packager adds it, ad-hoc signing keeps it); without it
# dyld honours DYLD_INSERT_LIBRARIES and a library could be injected into the genuine binary.
if [ "$(uname -s)" = Darwin ]; then
  signed=$(/usr/bin/codesign -dv ../../target/packages/Overdesk.app 2>&1) # not piped to grep -q: SIGPIPE fails pipefail
  grep -q 'flags=.*runtime' <<<"$signed" ||
    { echo "Release refused: Overdesk.app is not signed with the hardened runtime." >&2; exit 1; }
  # cargo-packager skips a resource path that matches nothing without saying so.
  for f in LICENSE THIRD-PARTY-NOTICES.txt; do
    [ -s "../../target/packages/Overdesk.app/Contents/Resources/$f" ] ||
      { echo "Release refused: Overdesk.app has no $f." >&2; exit 1; }
  done
fi
# .rpm (Fedora, openSUSE, RHEL family): cargo-packager has no rpm format. Metadata is in this crate's Cargo.toml.
if [ "$(uname -s)" = Linux ]; then
  command -v cargo-generate-rpm >/dev/null || { echo "Needs: cargo install cargo-generate-rpm --locked" >&2; exit 1; }
  (cd ../.. && cargo generate-rpm -p overdesk-app --payload-compress gzip -o target/packages/)
  check_packaged ../../target/packages
fi
echo "Packages in: $(cd ../.. && pwd)/target/packages"
ls ../../target/packages
