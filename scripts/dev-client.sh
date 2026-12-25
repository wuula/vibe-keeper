#!/bin/sh
set -eu

root_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
export PATH="$HOME/.cargo/bin:$PATH"

cd "$root_dir"

# The product is unreleased, so the dev loop never negotiates with a previously built Service: a
# stale binary may not even speak the current protocol, and a graceful CLI shutdown cannot reach
# it. Terminate every repo-local development process by executable path instead. Only processes
# whose command line belongs to this checkout are affected; unrelated dev servers stay untouched.
# The Tailscale Serve worker runs the Service binary too, but it must exit by itself once its
# Service is gone: it stops the Tailscale CLI it owns, which otherwise keeps holding port 443.
stop_repo_local_dev_processes() {
  stale_pids=$(ps -axo pid=,command= | awk -v root="$root_dir" '
    index($0, " --tailscale-serve-worker ") { next }
    index($0, root "/target/debug/vibe-service") ||
    index($0, root "/target/debug/vibe-desktop") ||
    index($0, root "/target/debug/Vibe Keeper Dev.app/") ||
    index($0, root "/apps/web/node_modules/.bin/vite") ||
    index($0, root "/apps/web/node_modules/.bin/tauri") { print $1 }
  ')
  for pid in $stale_pids; do
    kill "$pid" 2>/dev/null || true
  done
}

stop_repo_local_dev_processes

# Cargo never prunes a workspace target directory automatically. Reclaim it only after the old
# repo-local development processes have been stopped, and only when it exceeds 12 GiB.
sh "$root_dir/scripts/clean-dev-target.sh" "$root_dir"

cargo build -p vibe-service -p vibe-terminal-host -p vibe-cli

# Service resolves the Host beside its own executable using this versioned filename.
host_version=$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml)
cp "target/debug/vibe-terminal-host" "target/debug/vibe-terminal-host-$host_version"

# A Desktop process that survived the first pass can restart the old Service during the build.
stop_repo_local_dev_processes

export VIBE_SERVICE_BIN="$root_dir/target/debug/vibe-service"
export CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER="$root_dir/scripts/run-macos-dev-app.sh"
export CARGO_TARGET_X86_64_APPLE_DARWIN_RUNNER="$root_dir/scripts/run-macos-dev-app.sh"
cd "$root_dir/apps/desktop"
exec npm --prefix ../web exec tauri -- dev \
  --config "$root_dir/apps/desktop/src-tauri/tauri.dev.conf.json"
