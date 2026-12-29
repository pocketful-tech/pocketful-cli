#!/bin/sh
# Build release archives for whatever this Linux/macOS machine can build, into dist/<version>/.
#   - the host target
#   - x86_64-unknown-linux-musl via a rust:alpine container when Docker is running (not on a musl-less macOS host otherwise)
# Usage: scripts/build-local.sh [crate dir]
set -eu

here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "${1:-$here/..}" && pwd)
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$src/Cargo.toml" | head -n1)
out="${PF_OUT:-$here/../dist/$version}"
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

pack() { # target binary
  name="pf-$version-$1"
  mkdir -p "$stage/$name"
  cp "$2" "$stage/$name/pf"
  cp "$src/README.md" "$stage/$name/"
  printf 'pf %s\nPrivate software, all rights reserved (see Cargo.toml: license = "UNLICENSED").\n' "$version" > "$stage/$name/LICENSE.txt"
  tar -C "$stage" -czf "$out/$name.tar.gz" "$name"
  echo "  -> $out/$name.tar.gz"
}

host=$(rustc -vV | sed -n 's/^host: //p')
echo "Building $host ($version) ..."
(cd "$src" && cargo build --release --locked)
tdir="${CARGO_TARGET_DIR:-$src/target}"
"$tdir/release/pf" --version
pack "$host" "$tdir/release/pf"

if [ "$host" != "x86_64-unknown-linux-musl" ] && command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
  echo "Docker is running: building x86_64-unknown-linux-musl ..."
  mkdir -p "$stage/linux-out"
  docker run --rm -v "$src:/src:ro" -v "$stage/linux-out:/out" -v pf-cargo-registry:/usr/local/cargo/registry -v pf-target-musl:/build-target \
    rust:alpine sh -c 'mkdir -p /work && cp -r /src/Cargo.toml /src/Cargo.lock /src/src /work/ && cd /work && export CARGO_TARGET_DIR=/build-target && apk add --no-cache build-base >/dev/null && cargo build --release --locked --target x86_64-unknown-linux-musl && cp /build-target/x86_64-unknown-linux-musl/release/pf /out/pf && /out/pf --version'
  pack x86_64-unknown-linux-musl "$stage/linux-out/pf"
else
  echo "Skipping the Linux musl container build (host is already musl, or Docker is not running)."
fi

(
  cd "$out"
  rm -f SHA256SUMS
  if command -v sha256sum >/dev/null 2>&1; then sha256sum pf-*.tar.gz pf-*.zip 2>/dev/null > SHA256SUMS || true
  else shasum -a 256 pf-*.tar.gz > SHA256SUMS; fi
  ls -l
)
echo "Done: $out"
