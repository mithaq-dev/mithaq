#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Downloads the prebuilt checker `mithaq-check`, verifies its SHA-256 checksum, and installs it.
#
#   scripts/get-mithaq-check.sh [--version V] [--dir DIR] [--dry-run]
#
# V defaults to this Mithaq checkout's [workspace.package] version when run inside the Mithaq
# workspace, or 0.2.0-alpha.4 when run standalone; DIR defaults to ~/.local/bin. Uses `gh` when
# it is installed and logged in, falling back automatically to unauthenticated `curl`.
set -euo pipefail

repo="mithaq-dev/mithaq"
default_version="0.2.0-alpha.4"
script_dir="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$script_dir/.." 2>/dev/null && pwd || true)"
version=""
dir="$HOME/.local/bin"
dry_run=0

while (($#)); do
  case "$1" in
    --version)
      if (($# < 2)); then
        echo "get-mithaq-check: --version requires an argument" >&2
        exit 2
      fi
      version="$2"
      shift 2
      ;;
    --dir)
      if (($# < 2)); then
        echo "get-mithaq-check: --dir requires an argument" >&2
        exit 2
      fi
      dir="$2"
      shift 2
      ;;
    --dry-run)
      dry_run=1
      shift
      ;;
    -h|--help)
      sed -n '3,9p' "$0"
      exit 0
      ;;
    *)
      echo "get-mithaq-check: unknown argument $1" >&2
      exit 2
      ;;
  esac
done

if [[ -z "$version" ]]; then
  if [[ -n "$root" && -f "$root/Cargo.toml" && -d "$root/crates/mithaq-cli" ]] && grep -q 'mithaq-dev/mithaq' "$root/Cargo.toml"; then
    version="$(awk '
      /^\[/ { in_ws_pkg = ($0 == "[workspace.package]"); next }
      in_ws_pkg && /^version[[:space:]]*=[[:space:]]*"/ {
        sub(/^version[[:space:]]*=[[:space:]]*"/, "")
        sub(/".*$/, "")
        print
        exit
      }
    ' "$root/Cargo.toml" || true)"
  fi
  if [[ -z "$version" ]]; then
    version="$default_version"
  fi
fi

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) platform="linux-x86_64" ;;
  *) echo "get-mithaq-check: no prebuilt checker for $(uname -s) $(uname -m) yet (see docs/CHECKER.md)" >&2; exit 1 ;;
esac

tag="v$version"
archive="mithaq-check-$version-$platform.tar.gz"
base="https://github.com/$repo/releases/download/$tag"

if ((dry_run)); then
  echo "get-mithaq-check: dry-run: version=$version platform=$platform url=$base/$archive dir=$dir"
  exit 0
fi

tmp="$(mktemp -d "${TMPDIR:-/tmp}/mithaq-check.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

downloaded=0
if command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then
  if gh release download "$tag" -R "$repo" -p "$archive" -p "$archive.sha256" -D "$tmp" --clobber; then
    downloaded=1
  else
    echo "get-mithaq-check: gh release download failed; falling back to curl" >&2
    rm -f "$tmp/$archive" "$tmp/$archive.sha256"
  fi
fi
if (( ! downloaded )); then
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
