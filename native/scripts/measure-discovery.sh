#!/bin/bash
# Discovery qualification on macOS. Usage: measure-discovery.sh <entries> [cold-samples]
#
# Works in a new temporary directory and inside its own disk image, both removed
# on exit. A cold sample follows a detach and attach of that image, which drops
# the volume's own caches. The image file itself can stay in the host's cache,
# so this is a cold mount and not a cold disk.
set -euo pipefail

entries="${1:?Usage: measure-discovery.sh <entries> [cold-samples]}"
cold_samples="${2:-11}"
native="$(cd "$(dirname "$0")/.." && pwd)"
toolchain="${NATIVE_RUST:-1.100.1}"

cargo "+$toolchain" build --quiet --release --locked \
  --manifest-path "$native/core/Cargo.toml" --example discovery
bench="$native/core/target/release/examples/discovery"

work="$(mktemp -d "${TMPDIR:-/tmp}/vm-discovery.XXXXXX")"
volume="$work/volume"
detach() { hdiutil detach -quiet "$volume" 2>/dev/null || hdiutil detach -quiet -force "$volume"; }
cleanup() {
  if mount | grep -qF " $volume ("; then detach; fi
  rm -rf "$work"
}
trap cleanup EXIT
# Resolved, because discovery rejects a root that is itself a link.
work="$(cd "$work" && pwd -P)"
volume="$work/volume"

peak() { /usr/bin/time -l "$@" 2>&1 | awk '/maximum resident/ {r=$1} /peak memory footprint/ {f=$1} END {print r "," f}'; }

for shape in flat tree; do
  "$bench" create "$work/$shape" "$shape" "$entries"
  echo "== warm $shape"
  "$bench" warm "$work/$shape"
done
mkdir "$work/empty"
echo "== memory (maximum resident bytes, peak footprint bytes)"
echo "empty,$(peak "$bench" hold "$work/empty")"
echo "flat,$(peak "$bench" hold "$work/flat")"
echo "tree,$(peak "$bench" hold "$work/tree")"

image="$work/fixture.sparseimage"
attach() { hdiutil attach -quiet -nobrowse -mountpoint "$volume" "$image"; }
mkdir "$volume"
hdiutil create -quiet -size 2g -type SPARSE -fs APFS -volname vm-discovery "$image"
attach
touch "$volume/.metadata_never_index"
"$bench" create "$volume/tree" tree "$entries"
detach
echo "== cold mount, tree: first_batch_us,total_us, then the same mount again"
for ((sample = 0; sample < cold_samples; sample++)); do
  attach
  echo "cold,$("$bench" once "$volume/tree")"
  echo "again,$("$bench" once "$volume/tree")"
  detach
done
