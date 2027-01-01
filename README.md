# Save Sync

Play on one computer, stop, and go on from the same save on another. There is nothing to press.

- **Before the game starts**, it brings in the newest saves from your cloud folder.
- **A few seconds after every save**, and when you quit, it uploads yours.
- **Offline**, you play the saves you have. They sync at the next start with a connection.

The game's **Save Game** and **Load Game** menus show the computer each save was made on, such as
"Dubious Provenance (57%) - steammachine". Only the menu shows it: the saves and the names you gave
them do not change.

## Set up

Do this once on each computer, **first on the one whose saves you want to keep**. Start and quit the
game there once before you set up the others.

1. Run `./setup.sh` (on a Steam Machine: in Desktop Mode). It installs
   [rclone](https://rclone.org) if needed, signs you in to Dropbox in your browser, and installs the mod.
2. In the PengVIn launcher, open **Mods** and switch on **Save Sync**.

A computer that joins later takes the cloud's saves where both have one in the same slot, and adds
its other saves to the cloud. The saves it replaces are kept (see below).

### A computer without developer tools, such as a Steam Machine

Download `save-sync-installer.sh` from the
[latest release](https://github.com/The-Briel-Deal/pv_save_sync/releases/latest) and run it with
`bash save-sync-installer.sh`. It does what `setup.sh` does, with the mod already built.

### Google Drive instead

`./setup.sh drive`. Google Drive needs your own client ID, because rclone is retiring its shared one.
Follow [rclone's steps]) once and use the same ID
and secret on every computer. Publish the app in the Google console ("In production"): left in
"Testing", the sign-in ends every week.

### Anything else

Any [rclone remote](https://rclone.org/overview/) or folder works, such as a NAS. Put it on the first line
of `<mods folder>/.pengvin/data/save-sync/remote.txt`, for example `nas:games/pengvin` or
`/mnt/nas/pengvin`. The default is `pengvin:PengVIn-Saves`.

## If you played on two computers without a sync in between

Each save slot is decided on its own: the later save wins on every computer. The game shows a message.
The other one is kept in `saves-before-sync` in the game's save folder
(`~/.local/share/PengVIn/saves/7952987A/`), along with every save a sync replaced, for the last 30 syncs
that replaced any. To get one back, use the launcher's **Import saves** and pick
the numbered folder inside it (the number is the time of the sync; the highest is the latest).

## What is synced

All save slots, the autosave, playthroughs, pages and their names. Not synced: the game's own settings
(brightness, controls), PengVIn's settings, and phone photos.

## When something is wrong

The log is `<mods folder>/.pengvin/logs/save-sync.log`.

## Development

`cargo test` runs the sync against a stand-in for rclone. `./package.sh` makes the installer.

To release, set the new version in `Cargo.toml` and `mod.toml`, run `cargo check` to update `Cargo.lock`, commit,
and push a tag such as `v0.2.0`. GitHub Actions tests it and adds the installer to the releases.

`vendor/pengvin-mod` is PengVIn's mod
interface (MIT), copied so the mod builds without PengVIn's source.

## License

Save Sync is free software under the GNU General Public License, version 3 or (at your option) any later version:
see [LICENSE](LICENSE). The code that shows each save's computer in the game's menus (`src/rows.rs`) is adapted
from PengVIn, copyright the PengVIn contributors, under the same license. `vendor/pengvin-mod` keeps its own MIT
license. The source is at <https://github.com/The-Briel-Deal/pv_save_sync>.
