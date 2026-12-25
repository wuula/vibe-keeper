#!/bin/sh
# Once per project: create the two keys every published macOS build uses.
#
#   1. A self-signed "Vibe Keeper Release" certificate. macOS ties Automation and similar
#      permissions to the app's signature, so one fixed certificate keeps them after updates.
#      It does not make Gatekeeper trust the app; the first launch still needs "Open Anyway".
#   2. An update key. The app installs an update only when its signature matches this key.
#
# Back up the whole directory. Losing the update key means existing users can no longer update
# from inside the app; losing the certificate means they grant permissions again.
#
# Usage: scripts/release/create-release-keys.sh [DIRECTORY]   (default: ~/.vibe-keeper-release)
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
name="Vibe Keeper Release"
out="${1:-$HOME/.vibe-keeper-release}"
umask 077
mkdir -p "$out"
out=$(CDPATH= cd -- "$out" && pwd -P)
case "$out/" in
  "$(cd "$repo_root" && pwd -P)"/*) echo "refusing to write private keys inside the repository" >&2; exit 1 ;;
esac
if [ -n "$(ls -A "$out")" ]; then
  echo "$out is not empty; keep using the existing keys" >&2
  exit 1
fi
chmod 700 "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

password=$(openssl rand -hex 24)
printf '%s' "$password" > "$out/certificate-password.txt"
# 20 years: a new certificate makes every user grant permissions again.
openssl req -x509 -newkey rsa:3072 -nodes -days 7300 \
  -keyout "$work/key.pem" -out "$out/certificate.pem" -subj "/CN=$name" \
  -addext "basicConstraints=critical,CA:false" \
  -addext "keyUsage=critical,digitalSignature" \
  -addext "extendedKeyUsage=critical,codeSigning" 2>/dev/null
# OpenSSL 3 defaults to PKCS#12 ciphers that `security import` cannot read.
legacy=""
if openssl pkcs12 -help 2>&1 | grep -q -- "-legacy"; then legacy="-legacy"; fi
openssl pkcs12 -export $legacy -inkey "$work/key.pem" -in "$out/certificate.pem" \
  -name "$name" -out "$out/certificate.p12" -passout "file:$out/certificate-password.txt"

openssl rand -hex 24 | tr -d '\n' > "$out/update-key-password.txt"
npm --prefix "$repo_root/apps/web" exec tauri -- signer generate --ci \
  --password "$(cat "$out/update-key-password.txt")" --write-keys "$out/update.key" >/dev/null

echo "Created in $out. Back it up, and never commit or share it."
echo "Public update key for tauri.release.macos.conf.json: $out/update.key.pub"
