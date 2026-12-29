#!/bin/sh
# Install pf (Pocketful CLI) on Linux or macOS.
#   PF_REPO         GitHub repo (default pocketful-tech/pocketful-cli)
#   PF_VERSION      version without the pf-v prefix (default: latest pf-v* release)
#   PF_INSTALL_DIR  install directory (default ~/.local/bin)
#   PF_NO_LAUNCH    set to skip the "sign in now?" question at the end
#   GITHUB_TOKEN    optional; raises the GitHub API rate limit
set -eu

PF_REPO="${PF_REPO:-pocketful-tech/pocketful-cli}"
PF_VERSION="${PF_VERSION:-}"
PF_INSTALL_DIR="${PF_INSTALL_DIR:-$HOME/.local/bin}"
TOKEN="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
API="https://api.github.com/repos/$PF_REPO"

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "'$1' is required"; }

# fetch URL [accept] -> stdout
fetch() {
  _accept="${2:-}"
  if command -v curl >/dev/null 2>&1; then
    if [ -n "$TOKEN" ]; then
      curl -fsSL -H "Authorization: Bearer $TOKEN" ${_accept:+-H "Accept: $_accept"} "$1"
    else
      curl -fsSL ${_accept:+-H "Accept: $_accept"} "$1"
    fi
  elif command -v wget >/dev/null 2>&1; then
    if [ -n "$TOKEN" ]; then
      wget -qO- --header="Authorization: Bearer $TOKEN" ${_accept:+--header="Accept: $_accept"} "$1"
    else
      wget -qO- ${_accept:+--header="Accept: $_accept"} "$1"
    fi
  else
    die "curl or wget is required"
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | awk '{print $1}'
  elif command -v openssl >/dev/null 2>&1; then openssl dgst -sha256 "$1" | awk '{print $NF}'
  else die "no sha256 tool found (sha256sum, shasum or openssl)"; fi
}

need tar
need uname

os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Linux)
    case "$arch" in
      x86_64|amd64) target="x86_64-unknown-linux-musl" ;;
      aarch64|arm64) target="aarch64-unknown-linux-musl" ;;
      *) die "unsupported Linux architecture: $arch" ;;
    esac ;;
  Darwin) target="universal-apple-darwin" ;;
  *) die "unsupported OS: $os (on Windows use install.ps1)" ;;
esac

if [ -z "$PF_VERSION" ]; then
  say "Looking up the latest pf release in $PF_REPO ..."
  PF_VERSION=$(fetch "$API/releases?per_page=50" \
    | sed -n 's/.*"tag_name": *"pf-v\([^"]*\)".*/\1/p' | head -n1) || true
  [ -n "$PF_VERSION" ] || die "no pf-v* release found in $PF_REPO (rate limited? set GITHUB_TOKEN)"
fi
PF_VERSION="${PF_VERSION#pf-v}"; PF_VERSION="${PF_VERSION#v}"
tag="pf-v$PF_VERSION"
archive="pf-$PF_VERSION-$target.tar.gz"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

if [ -n "$TOKEN" ]; then
  # Private repos: download release assets through the API.
  rel=$(fetch "$API/releases/tags/$tag") || die "release $tag not found"
  asset_url() {
    printf '%s\n' "$rel" | awk -v want="$1" '
      /"url": *"[^"]*\/releases\/assets\/[0-9]+"/ { u=$0; sub(/.*"url": *"/,"",u); sub(/".*/,"",u) }
      /"name": *"/ { n=$0; sub(/.*"name": *"/,"",n); sub(/".*/,"",n); if (n==want) { print u; exit } }'
  }
  get_asset() {
    url=$(asset_url "$1"); [ -n "$url" ] || die "asset $1 not found in release $tag"
    fetch "$url" "application/octet-stream" > "$2"
  }
else
  base="https://github.com/$PF_REPO/releases/download/$tag"
  get_asset() { fetch "$base/$1" > "$2"; }
fi

say "Downloading $archive ..."
get_asset "$archive" "$tmp/$archive" || die "could not download $archive"
get_asset "SHA256SUMS" "$tmp/SHA256SUMS" || die "could not download SHA256SUMS"

expected=$(awk -v f="$archive" '$2==f || $2=="*"f {print $1; exit}' "$tmp/SHA256SUMS")
[ -n "$expected" ] || die "$archive is not listed in SHA256SUMS"
actual=$(sha256_of "$tmp/$archive")
if [ "$expected" != "$actual" ]; then
  die "checksum mismatch for $archive (expected $expected, got $actual); not installing"
fi
say "Checksum OK ($actual)"

tar -xzf "$tmp/$archive" -C "$tmp"
bin="$tmp/pf-$PF_VERSION-$target/pf"
[ -f "$bin" ] || die "archive does not contain pf"

mkdir -p "$PF_INSTALL_DIR"
cp "$bin" "$PF_INSTALL_DIR/pf.new"
chmod 755 "$PF_INSTALL_DIR/pf.new"
mv -f "$PF_INSTALL_DIR/pf.new" "$PF_INSTALL_DIR/pf"
say "Installed $("$PF_INSTALL_DIR/pf" --version 2>/dev/null || echo pf) to $PF_INSTALL_DIR/pf"

case ":$PATH:" in
  *":$PF_INSTALL_DIR:"*) ;;
  *)
    say ""
    say "$PF_INSTALL_DIR is not on your PATH. Add this to your shell profile:"
    say "  export PATH=\"$PF_INSTALL_DIR:\$PATH\"" ;;
esac
# Offer to sign in right away. `curl | sh` reads the script from stdin, so ask on the terminal itself.
if [ -z "${PF_NO_LAUNCH:-}" ] && [ -t 1 ] && { : </dev/tty; } 2>/dev/null; then
  printf 'Sign in and open Pocketful CLI now? [Y/n] '
  read -r answer </dev/tty || answer=n
  case "$answer" in
    [nN]*) ;;
    *) "$PF_INSTALL_DIR/pf" tui </dev/tty >/dev/tty 2>&1 || true ;;
  esac
fi
say "Run 'pf' any time to open the terminal, or 'pf --help' for commands."
