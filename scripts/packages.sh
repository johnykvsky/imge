#!/bin/sh
# Lists newer versions of the packages imge uses. Changes nothing (not even Cargo.lock).
set -eu
cd "$(dirname "$0")/.."

echo "Checking crates.io for newer versions (nothing is changed)..."
out=$(cargo update --dry-run --verbose 2>&1) || { echo "$out"; exit 1; }

# Packages named in our own Cargo.toml.
ours=$(sed -n 's/^\([A-Za-z0-9_-]*\) *=.*/\1/p' Cargo.toml | sort -u)

echo "$out" | awk -v ours="$ours" '
BEGIN { n = split(ours, o, "\n"); for (i = 1; i <= n; i++) mine[o[i]] = 1 }
$1 == "Updating" && $3 ~ /^v/ { upd[++u] = sprintf("  %-24s %s -> %s%s", $2, substr($3, 2), substr($5, 2), mine[$2] ? "   (ours)" : "") }
$1 == "Unchanged" { v = $5; gsub(/[()v,]/, "", v)
                    held[++h] = sprintf("  %-24s %s -> %s%s", $2, substr($3, 2), v, mine[$2] ? "   (ours: change Cargo.toml)" : "   (pinned by another package)") }
END {
  if (u == 0 && h == 0) { print "\nEverything is at its newest version."; exit }
  if (u > 0) {
    print "\nNewer compatible versions (`cargo update` would take them):"
    for (i = 1; i <= u; i++) print upd[i]
  }
  if (h > 0) {
    print "\nHeld back by a version requirement (newer major version, or pinned):"
    for (i = 1; i <= h; i++) print held[i]
  }
}'
