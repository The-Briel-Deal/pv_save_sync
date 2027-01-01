#!/usr/bin/env bash
# Makes dist/save-sync-installer.sh: one file that installs Save Sync, already built, on any
# x86-64 Linux computer with glibc 2.34 or later (SteamOS included).
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"
# For any x86-64 processor, whatever this computer's cargo settings say.
RUSTFLAGS="-C target-cpu=x86-64" cargo build --release --locked --target x86_64-unknown-linux-gnu
lib=target/x86_64-unknown-linux-gnu/release/libsave_sync.so
newest=$(objdump -T "$lib" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)
[ "$(printf '%s\n' GLIBC_2.34 "$newest" | sort -V | tail -1)" = GLIBC_2.34 ] || { echo "The build needs $newest" >&2; exit 1; }

work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
cp "$lib" setup.sh mod.toml icon.svg README.md LICENSE "$work/"
cp vendor/pengvin-mod/LICENSE "$work/LICENSE-pengvin-mod"
mkdir -p dist
{
    cat <<'STUB'
#!/usr/bin/env bash
# Save Sync for PengVIn: installs the mod, already built. Usage: bash save-sync-installer.sh [dropbox|drive]
set -euo pipefail
dir=$(mktemp -d); trap 'rm -rf "$dir"' EXIT
sed '1,/^__FILES__$/d' "$0" | tar -xz -C "$dir"
bash "$dir/setup.sh" "$@"
exit
__FILES__
STUB
    tar -C "$work" --owner=0 --group=0 -cz .
} > dist/save-sync-installer.sh
chmod +x dist/save-sync-installer.sh
echo "Made dist/save-sync-installer.sh ($(du -h dist/save-sync-installer.sh | cut -f1))"
