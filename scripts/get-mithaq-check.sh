#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Downloads the prebuilt checker `mithaq-check`, verifies its SHA-256 checksum, and installs it.
#
#   scripts/get-mithaq-check.sh [--version V] [--dir DIR]
#
# V defaults to this checkout's version (Cargo.toml); DIR to ~/.local/bin. Uses `gh` when it is
# installed and logged in (needed while the repository is private), `curl` otherwise.
set -euo pipefail

repo="mithaq-dev/mithaq"
root="$(cd "$(dirname "$0")/.." && pwd)"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
dir="$HOME/.local/bin"
while (($#)); do
  case "$1" in
    --version) version="$2"; shift 2 ;;
    --dir) dir="$2"; shift 2 ;;
    -h|--help) sed -n '3,8p' "$0"; exit 0 ;;
    *) echo "get-mithaq-check: unknown argument $1" >&2; exit 2 ;;
  esac
done

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) platform="linux-x86_64" ;;
  *) echo "get-mithaq-check: no prebuilt checker for $(uname -s) $(uname -m) yet (see docs/CHECKER.md)" >&2; exit 1 ;;
esac

tag="v$version"
archive="mithaq-check-$version-$platform.tar.gz"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/mithaq-check.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

if command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then
  gh release download "$tag" -R "$repo" -p "$archive" -p "$archive.sha256" -D "$tmp"
else
  base="https://github.com/$repo/releases/download/$tag"
  curl -fsSL -o "$tmp/$archive" "$base/$archive"
  curl -fsSL -o "$tmp/$archive.sha256" "$base/$archive.sha256"
fi

(cd "$tmp" && sha256sum -c "$archive.sha256")
mkdir -p "$dir"
tar -xzf "$tmp/$archive" -C "$tmp"
install -m 0755 "$tmp/mithaq-check" "$dir/mithaq-check"
install -m 0644 "$tmp/LICENSE" "$dir/mithaq-check.LICENSE"
echo "get-mithaq-check: installed $dir/mithaq-check ($version); its license: $dir/mithaq-check.LICENSE"
case ":$PATH:" in *":$dir:"*) ;; *) echo "get-mithaq-check: $dir is not on PATH; add it, or set MITHAQ_CHECK=$dir/mithaq-check" ;; esac
