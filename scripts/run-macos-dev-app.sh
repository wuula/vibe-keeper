#!/bin/sh
set -eu

if [ "$(uname -s)" != "Darwin" ]; then
  exec "$@"
fi

if [ "$#" -lt 1 ]; then
  echo "missing development executable" >&2
  exit 2
fi

root_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
executable=$1
shift
executable_dir=$(CDPATH= cd -- "$(dirname -- "$executable")" && pwd)
executable="$executable_dir/$(basename -- "$executable")"
bundle_dir="$executable_dir/Vibe Keeper Dev.app"
staging_root=$(mktemp -d "$executable_dir/.vibe-keeper-dev.XXXXXX")
staging_bundle="$staging_root/Vibe Keeper Dev.app"

cleanup() {
  rm -rf "$staging_root"
}
trap cleanup EXIT HUP INT TERM

mkdir -p "$staging_bundle/Contents/MacOS" "$staging_bundle/Contents/Resources"
cp "$root_dir/apps/desktop/src-tauri/dev-app/Info.plist" "$staging_bundle/Contents/Info.plist"
cp "$root_dir/apps/desktop/src-tauri/icons/icon.icns" "$staging_bundle/Contents/Resources/icon.icns"
cp "$executable" "$staging_bundle/Contents/MacOS/vibe-desktop"
chmod 755 "$staging_bundle/Contents/MacOS/vibe-desktop"
codesign --force --sign - --timestamp=none \
  --identifier local.vibe-keeper.desktop.dev "$staging_bundle" >/dev/null

rm -rf "$bundle_dir"
mv "$staging_bundle" "$bundle_dir"
trap - EXIT HUP INT TERM
rmdir "$staging_root"

exec "$bundle_dir/Contents/MacOS/vibe-desktop" "$@"
