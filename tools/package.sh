#!/bin/sh
# Builds the static aarch64 binary and the Store package for the current
# tag: itchio-<version>.tar.gz with everything under itchio/, as
# docs/modulos.md section 8 asks. The tree comes from `git archive` of the
# tag (no links, no .git); bin/itchio is added from the build.
#
#   tools/package.sh v0.1.0 ../dist
set -eu
tag=${1:?tag, e.g. v0.1.0}
out=${2:-..}
version=${tag#v}
grep -q "^version = \"$version\"" module.toml || { echo "module.toml is not $version" >&2; exit 1; }

cargo build --release --target aarch64-unknown-linux-musl
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
git archive --format=tar --prefix=itchio/ "$tag" | tar -x -C "$stage"
# Sources and tests stay in the repository, not on the device.
rm -rf "$stage/itchio/src" "$stage/itchio/tests" "$stage/itchio/tools" "$stage/itchio/.cargo" \
       "$stage/itchio/Cargo.toml" "$stage/itchio/Cargo.lock" "$stage/itchio/.gitignore"
mkdir -p "$stage/itchio/bin"
cp target/aarch64-unknown-linux-musl/release/itchio "$stage/itchio/bin/itchio"
chmod 0755 "$stage/itchio/bin/itchio"
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$out/itchio-$version.tar.gz" itchio
ls -l "$out/itchio-$version.tar.gz"
