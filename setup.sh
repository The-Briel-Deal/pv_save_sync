#!/usr/bin/env bash
# Sets up Save Sync on this computer: rclone, your cloud account, and the mod itself.
# Needs no root, so it also works on SteamOS (in Desktop Mode). Safe to run again.
#
#   ./setup.sh            Dropbox (nothing to prepare)
#   ./setup.sh drive      Google Drive (needs your own Google client ID, see README.md)
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"
export PATH="$HOME/.local/bin:$HOME/bin:$HOME/.cargo/bin:$PATH"
cloud=${1:-dropbox}
config=${XDG_CONFIG_HOME:-$HOME/.config}/PengVIn/config.toml
data=${XDG_DATA_HOME:-$HOME/.local/share}/PengVIn

case $cloud in dropbox|drive) ;; *) echo "Usage: $0 [dropbox|drive]" >&2; exit 2;; esac

if ! command -v rclone >/dev/null; then
    echo "==> Installing rclone into ~/.local/bin"
    tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
    version=$(curl -fsSL https://downloads.rclone.org/version.txt | awk '{print $2}')
    zip=rclone-$version-linux-amd64.zip
    curl -fsSL -o "$tmp/$zip" "https://downloads.rclone.org/$version/$zip"
    curl -fsSL -o "$tmp/SHA256SUMS" "https://downloads.rclone.org/$version/SHA256SUMS"
    (cd "$tmp" && grep " $zip\$" SHA256SUMS | sha256sum -c --quiet -)
    python3 -m zipfile -e "$tmp/$zip" "$tmp"
    install -Dm755 "$tmp/rclone-$version-linux-amd64/rclone" "$HOME/.local/bin/rclone"
fi

if ! rclone listremotes | grep -qx 'pengvin:'; then
    echo "==> Signing in: a browser window opens"
    if [ -n "${SSH_CONNECTION:-}" ]; then
        read -r _ _ address _ <<<"$SSH_CONNECTION"
        echo "    Over SSH, first run this on the computer with the browser, then open the link below there:"
        echo "    ssh -N -L 53682:127.0.0.1:53682 $USER@$address"
    fi
    if [ "$cloud" = drive ]; then
        read -rp "Google client ID: " id
        read -rsp "Google client secret: " secret; echo
        # drive.file: rclone sees only the files it made itself, not the rest of your Drive.
        rclone config create pengvin drive scope=drive.file client_id="$id" client_secret="$secret" >/dev/null
    else
        rclone config create pengvin dropbox >/dev/null
    fi
fi
echo "==> Checking the cloud account"
rclone mkdir pengvin:PengVIn-Saves
rclone lsf pengvin:PengVIn-Saves >/dev/null

# The installer made by package.sh carries the mod already built.
lib=libsave_sync.so
if [ ! -f "$lib" ]; then
    lib=target/release/libsave_sync.so
    if command -v cargo >/dev/null && command -v cc >/dev/null; then
        echo "==> Building the mod"
        cargo build --release --locked --quiet
    elif [ ! -f "$lib" ]; then
        echo "This computer cannot build the mod. Run ./package.sh on one that can, and use the installer it makes." >&2
        exit 1
    fi
fi

# The folder set in PengVIn, under [title].
mods=$(python3 - "$config" <<'PY'
import os, sys, tomllib
try:
    with open(sys.argv[1], "rb") as f:
        print(os.path.expanduser(tomllib.load(f).get("title", {}).get("mods", "")))
except FileNotFoundError:
    pass
PY
)
chosen=$mods
mods=${mods:-$data/mods}
mkdir -p "$mods/save-sync"
# Beside, then renamed: a running game keeps the library it opened.
install -m755 "$lib" "$mods/save-sync/.libsave_sync.so.new"
mv "$mods/save-sync/.libsave_sync.so.new" "$mods/save-sync/libsave_sync.so"
install -m644 mod.toml icon.svg README.md LICENSE "$mods/save-sync/"
# The installer has it beside this script, a checkout in vendor/.
for license in LICENSE-pengvin-mod vendor/pengvin-mod/LICENSE; do
    [ ! -f "$license" ] || install -m644 "$license" "$mods/save-sync/LICENSE-pengvin-mod"
done

echo
echo "Installed in $mods/save-sync"
[ -n "$chosen" ] || echo "In the PengVIn launcher, open Mods and choose the folder $mods"
echo "In the PengVIn launcher, open Mods and switch on Save Sync. That is all."
