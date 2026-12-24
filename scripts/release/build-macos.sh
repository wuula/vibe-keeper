#!/bin/sh
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$repo_root"

if [ -n "$(git status --porcelain)" ]; then
  echo "release preflight failed: worktree must be clean" >&2
  exit 1
fi
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  if ! rustup target list --installed | grep -Fx "$target" >/dev/null; then
    echo "release preflight failed: Rust target $target is not installed" >&2
    exit 1
  fi
done

commit=$(git rev-parse HEAD)
export VIBE_BUILD_COMMIT="$commit"
export VIBE_RELEASE_TARGET=universal-apple-darwin
export VIBE_RELEASE_ARCH=universal
bundle_config=$(node scripts/release/config-overlay.mjs)
host_name=$(node scripts/release/config-overlay.mjs --host-name)

npm --prefix apps/web exec tauri -- build \
  --ci \
  --target "$VIBE_RELEASE_TARGET" \
  --config apps/desktop/src-tauri/tauri.release.macos.conf.json \
  --config "$bundle_config"

bundle_root="$repo_root/target/$VIBE_RELEASE_TARGET/release/bundle"
app="$bundle_root/macos/Vibe Keeper.app"
desktop="$app/Contents/MacOS/vibe-desktop"
node scripts/release/verify-macos-app.mjs "$app"
service="$app/Contents/MacOS/vibe-service"
cli="$app/Contents/MacOS/vibe-keeper"
host="$app/Contents/MacOS/$host_name"
dmg_list=$(find "$bundle_root/dmg" -maxdepth 1 -type f -name '*.dmg' -print)
dmg_count=$(printf '%s\n' "$dmg_list" | awk 'NF { count += 1 } END { print count + 0 }')

if [ ! -d "$app" ] || [ "$dmg_count" -ne 1 ]; then
  echo "release build failed: expected one app and exactly one DMG, found $dmg_count DMGs" >&2
  exit 1
fi
dmg=$dmg_list

manifest="$bundle_root/release-manifest-macos.json"
manifest_candidate="$bundle_root/.release-manifest-macos-$$.json"
node scripts/release/manifest.mjs create \
  --root "$bundle_root" \
  --platform macos \
  --target "$VIBE_RELEASE_TARGET" \
  --output "$manifest_candidate" \
  --component "desktop=$desktop" \
  --component "service=$service" \
  --component "cli=$cli" \
  --component "terminal_host=$host" \
  --artifact "dmg=$dmg"
node scripts/release/manifest.mjs verify \
  --root "$bundle_root" \
  --manifest "$manifest_candidate"
mv -f "$manifest_candidate" "$manifest"

echo "macOS unsigned preview release verified at $bundle_root"
