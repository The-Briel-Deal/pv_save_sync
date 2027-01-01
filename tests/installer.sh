#!/usr/bin/env bash
# Runs the installer package.sh made in an empty home folder, with a stand-in for rclone, on a
# computer that cannot build the mod.
set -euo pipefail
installer=$(dirname "$(readlink -f "$0")")/../dist/save-sync-installer.sh
home=$(mktemp -d); trap 'rm -rf "$home"' EXIT
mkdir -p "$home/.local/bin" "$home/.config/PengVIn"
printf '[title]\nmods = "%s/my mods"\n' "$home" > "$home/.config/PengVIn/config.toml"
cat > "$home/.local/bin/rclone" <<'RCLONE'
#!/bin/sh
echo "$*" >> "$HOME/calls"
[ "$1" != listremotes ] || echo pengvin:
RCLONE
for tool in cargo cc; do printf '#!/bin/sh\necho "The installer ran %s" >&2; exit 1\n' $tool > "$home/.local/bin/$tool"; done
chmod +x "$home"/.local/bin/*
env -i HOME="$home" USER=player PATH=/usr/bin:/bin bash "$installer"

mod="$home/my mods/save-sync"
for file in libsave_sync.so mod.toml icon.svg README.md LICENSE LICENSE-pengvin-mod; do [ -s "$mod/$file" ] || { echo "No $file" >&2; exit 1; }; done
python3 - "$mod/libsave_sync.so" <<'PY'
import ctypes, sys
assert ctypes.CDLL(sys.argv[1]).pengvin_mod_entry, "no entry point"
PY
grep -qx 'mkdir pengvin:PengVIn-Saves' "$home/calls"
if grep -q '^config' "$home/calls"; then echo "It signed in again" >&2; exit 1; fi
echo "The installer works"
