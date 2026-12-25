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

# Release keys come from create-release-keys.sh (a directory locally, secrets in CI). Without them
# the build still works, but it is ad-hoc signed and cannot be installed as an in-app update.
keys="${VIBE_RELEASE_KEYS:-$HOME/.vibe-keeper-release}"
if [ -f "$keys/certificate.p12" ] && [ -f "$keys/update.key" ]; then
  work=$(mktemp -d)
  keychain="$work/signing.keychain-db"
  previous_keychains=$(security list-keychains -d user)
  restore_keychains() {
    # The list is printed as quoted paths, one per line.
    printf '%s\n' "$previous_keychains" | xargs security list-keychains -d user -s
    security delete-keychain "$keychain" 2>/dev/null || true
    rm -rf "$work"
  }
  trap restore_keychains EXIT
  trap 'exit 1' INT TERM HUP
  keychain_password=$(openssl rand -hex 16)
  security create-keychain -p "$keychain_password" "$keychain"
  security set-keychain-settings -lut 7200 "$keychain"
  security unlock-keychain -p "$keychain_password" "$keychain"
  security import "$keys/certificate.p12" -k "$keychain" \
    -P "$(cat "$keys/certificate-password.txt")" -T /usr/bin/codesign >/dev/null
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
    -k "$keychain_password" "$keychain" >/dev/null
  printf '%s\n' "$previous_keychains" | xargs security list-keychains -d user -s "$keychain"
  export VIBE_SIGNING_IDENTITY="Vibe Keeper Release"
  TAURI_SIGNING_PRIVATE_KEY=$(cat "$keys/update.key")
  TAURI_SIGNING_PRIVATE_KEY_PASSWORD=$(cat "$keys/update-key-password.txt")
  export TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
else
  echo "release keys not found in $keys: building without a fixed signature or update archive" >&2
fi

bundle_config=$(node scripts/release/config-overlay.mjs)
host_name=$(node scripts/release/config-overlay.mjs --host-name)

npm --prefix apps/web exec tauri -- build \
  --ci \
  --target "$VIBE_RELEASE_TARGET" \
  --config apps/desktop/src-tauri/tauri.release.macos.conf.json \
  --config "$bundle_config" ${VIBE_BUILD_EXTRA_ARGS:-}

bundle_root="$repo_root/target/$VIBE_RELEASE_TARGET/release/bundle"
app="$bundle_root/macos/Vibe Keeper.app"
desktop="$app/Contents/MacOS/vibe-desktop"
node scripts/release/verify-macos-app.mjs "$app"
if [ -n "${VIBE_SIGNING_IDENTITY:-}" ]; then
  codesign -dvv "$app" 2>&1 | grep -Fx "Authority=$VIBE_SIGNING_IDENTITY" >/dev/null || {
    echo "release build failed: the app is not signed with $VIBE_SIGNING_IDENTITY" >&2
    exit 1
  }
  node scripts/release/update-manifest.mjs "$bundle_root/macos"
fi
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

# macOS blocks a downloaded DMG whose signature Apple does not trust, on top of blocking the app
# inside it. An unsigned DMG opens normally, so users only have to allow the app itself.
if codesign -d "$dmg" 2>/dev/null; then
  unsigned_dmg="$bundle_root/.unsigned-$$.dmg"
  hdiutil convert "$dmg" -quiet -format UDZO -o "$unsigned_dmg"
  mv -f "$unsigned_dmg" "$dmg"
fi
if codesign -d "$dmg" 2>/dev/null; then
  echo "release build failed: the DMG must not carry its own signature" >&2
  exit 1
fi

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
