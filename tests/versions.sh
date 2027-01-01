#!/usr/bin/env bash
# Cargo.toml and mod.toml must give the same version, and so must the tag of a release.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")/.."
version() { sed -n 's/^version = "\(.*\)"$/\1/p' "$1" | head -1; }
cargo=$(version Cargo.toml) mod=$(version mod.toml)
[ "$cargo" = "$mod" ] || { echo "Cargo.toml says $cargo, mod.toml says $mod" >&2; exit 1; }
if [ "${GITHUB_REF_TYPE:-}" = tag ] && [ "$GITHUB_REF_NAME" != "v$cargo" ]; then
    echo "The tag is $GITHUB_REF_NAME, but the version is $cargo: change both .toml files, or tag v$cargo" >&2
    exit 1
fi
echo "Version $cargo"
