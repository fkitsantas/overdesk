# shellcheck shell=bash
# Sourced by scripts/package.sh, here and in the Pro repo.
# The tools cargo-packager downloads without checking them run on the build machine or end up in the package, so each
# must be a file packaging-tools.sha256 names. Names are paths under cargo-packager's cache folder. linuxdeploy is
# listed twice: as downloaded, and as packaging leaves it (three header bytes zeroed).
# Those download names and URLs belong to one cargo-packager version; another could fetch a tool nothing here checks.
[ "$(cargo packager --version)" = "cargo-packager 0.11.8" ] ||
  { echo "Release refused: needs cargo-packager 0.11.8" >&2; exit 1; }
TOOLS_LIST="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/packaging-tools.sha256"
APPIMAGE_RUNTIME=20251108 # a fixed release of github.com/AppImage/type2-runtime, not its rolling `continuous`

listed() { # <file> <name>
  local sum
  sum=$(sha256sum <"$1" | cut -d' ' -f1) && grep -qx "$sum  $2" "$TOOLS_LIST"
}

refused() { # <what>
  echo "Release refused: $1 is not in $TOOLS_LIST." >&2
  echo "The appimage plugin comes from a rolling 'continuous' tag: after an upstream refresh the list needs updating (docs/PACKAGING.md in the open repo)." >&2
}

check_tools() { # <tools folder> <name>...
  local dir=$1 name
  shift
  for name in "$@"; do
    listed "$dir/$name" "$name" || { refused "$dir/$name"; echo "Delete the file to download it again." >&2; return 1; }
  done
}

# Puts a tool where cargo-packager looks, which then does not download it itself. Nothing unlisted gets there.
fetch_tool() { # <tools folder> <name> <url>
  local file=$1/$2
  if [ ! -f "$file" ]; then
    mkdir -p "$(dirname "$file")" && curl -fsSL -o "$file.part" "$3" || return 1
    listed "$file.part" "$2" || { rm -f "$file.part"; refused "the download of $3"; return 1; }
    mv "$file.part" "$file" || return 1
  fi
  # linuxdeploy passes over a plugin that is not executable and silently uses its own bundled one.
  chmod +x "$file" && check_tools "$1" "$2"
}

# Before `cargo packager` on macOS: the create-dmg script it would otherwise download unchecked and run. Sets
# DMG_TOOLS_DIR for the second check_tools after packaging.
dmg_tools() {
  DMG_TOOLS_DIR=$HOME/Library/Caches/.cargo-packager
  fetch_tool "$DMG_TOOLS_DIR" DMG/script/create-dmg \
    https://raw.githubusercontent.com/create-dmg/create-dmg/28867ba3563ddef62f55dcf130677103b4296c42/create-dmg
}

# Before `cargo packager` on Linux: fetch and check all it would download. Sets APPIMAGE_TOOLS_DIR and APPIMAGE_TOOLS
# for the second check_tools after packaging.
appimage_tools() { # <arch, as uname -m>
  local cache=${XDG_CACHE_HOME:-} releases=https://github.com/tauri-apps/binary-releases/releases/download
  [[ $cache = /* ]] || cache=$HOME/.cache # cargo-packager ignores a relative XDG_CACHE_HOME
  APPIMAGE_TOOLS_DIR=$cache/.cargo-packager
  APPIMAGE_TOOLS=("AppImage/AppRun-$1" "AppImage/linuxdeploy-$1.AppImage" AppImage/linuxdeploy-plugin-appimage.AppImage
    "AppImage/runtime-$APPIMAGE_RUNTIME-$1")
  fetch_tool "$APPIMAGE_TOOLS_DIR" "${APPIMAGE_TOOLS[0]}" "$releases/apprun-old/AppRun-$1" &&
    fetch_tool "$APPIMAGE_TOOLS_DIR" "${APPIMAGE_TOOLS[1]}" "$releases/linuxdeploy/linuxdeploy-$1.AppImage" &&
    fetch_tool "$APPIMAGE_TOOLS_DIR" "${APPIMAGE_TOOLS[2]}" \
      "https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/continuous/linuxdeploy-plugin-appimage-$1.AppImage" &&
    fetch_tool "$APPIMAGE_TOOLS_DIR" "${APPIMAGE_TOOLS[3]}" \
      "https://github.com/AppImage/type2-runtime/releases/download/$APPIMAGE_RUNTIME/runtime-$1" || return 1
  # The appimage plugin downloads a runtime, unchecked, unless it is given one; it is part of every AppImage.
  export LDAI_RUNTIME_FILE="$APPIMAGE_TOOLS_DIR/${APPIMAGE_TOOLS[3]}"
}
