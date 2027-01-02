# HearthSync

Keeps World of Warcraft settings and addons in step between your computers, Windows, macOS and Linux (beta), via
your own storage: Google Drive, OneDrive, Dropbox, iCloud Drive, or a shared directory (a network share, a NAS, or
a directory a sync program keeps in step).

**[Download](https://github.com/sememtac/HearthSync/releases/latest)** ·
[Website](https://sememtac.github.io/HearthSync/) · [Privacy policy](https://sememtac.github.io/HearthSync/privacy.html) ·
[Terms of service](https://sememtac.github.io/HearthSync/terms.html)

- **Whoever plays wins.** The computer where WoW starts uploads when you quit; your other computers download
  while their game is closed.
- **Your choice of what syncs.** Settings (`WTF/Account`) and addons, for each game client and computer.
  What a computer leaves out it neither downloads nor removes from the storage. `Config.wtf` (graphics and
  sound) never syncs.
- **You choose the direction.** By default every computer uploads its changes and downloads the others'. For
  any game client, a computer can instead only download or only upload.
- **Nothing lost.** History keeps earlier versions and spare copies, and backups are a click away.
- **Ask first, if you like.** Approve uploads and downloads in app or right from notification.
- **Light.** A native settings window; while it's closed, only the tray icon runs. HearthSync updates itself.

<p align="center"><img src="docs/img/app.jpg" alt="HearthSync's settings window" width="360"></p>

## Using it

HearthSync lives in the tray (Windows and Linux) or the menu bar (macOS). The first time it opens its settings
window: choose the storage and sign in, check the World of Warcraft folder and what to sync, and that's it. It runs
when the computer starts, claims the settings when WoW starts, uploads them when WoW exits, and downloads another
computer's newer settings while the game is closed.

HearthSync updates itself from the latest published release: it checks a minute after starting and every
six hours, and installs only while WoW is closed and no sync is running (or use **Check for updates** in the
menu). Automatic installs can be turned off in Settings.

Windows builds are signed with Azure Artifact Signing (`scripts/sign-windows.ps1`): the release workflow
signs through GitHub's OIDC login to Azure, and local builds through `az login`, so no signing secret is
stored anywhere. Mac builds are signed with an Apple Developer ID certificate and notarized by Apple in the release
workflow; the certificate and the notarization key are secrets of its release environment only.

### Installing on macOS

1. Open the `.dmg` and drag HearthSync to Applications.
2. Open HearthSync. macOS asks whether to open an app downloaded from the internet; click **Open**.

Updates install on their own.

### Installing on Linux (beta)

HearthSync on Linux is new. It works with WoW run by Wine or Proton (through Lutris, Steam or Bottles), on any
desktop, Omarchy and other Hyprland setups included. Reports of what works and what does not are welcome on GitHub.

1. Download the `.AppImage`, make it executable (`chmod +x HearthSync_*.AppImage`), and run it.
2. Choose your storage and sign in, check the game directory and what to sync, then **Save**. HearthSync looks
   for WoW in the usual Wine, Lutris, Steam and Bottles places (and the prefixes named in Lutris' game settings),
   Omarchy's own Battle.net install in `~/Games/battlenet` included; otherwise choose the `World of Warcraft`
   directory inside the Wine folder's `drive_c`.

Updates install on their own: the AppImage replaces itself. Good to know:

- Run HearthSync as an ordinary program, not inside a sandbox or container: there it cannot see when WoW runs, so
  it keeps waiting as if the game were open. The same goes for a system whose `/proc` shows only the programs one
  may trace (`hidepid=4`).
- Under Wine, HearthSync tells which game version is running by the folder the game starts from, as Windows names
  it. A game started from a folder named like another version's folder (`_classic_` while it syncs `_retail_`),
  link or not, counts as that version: avoid such folders.
- Linux tells apart names that differ only in upper and lower case (`SavedVariables` and `savedvariables`);
  Windows, most Macs and WoW under Wine take them for one. Where two such names meet, in your files or in a
  download, HearthSync stops and names them: keep only one.
- If the AppImage does not start, the system may lack FUSE (the `fuse3` package; most current desktops, Omarchy
  among them, have it), or start it with `--appimage-extract-and-run`.
- iCloud Drive is not available on Linux.
- Where notifications show no buttons, clicking the notification opens HearthSync to
  approve an upload or download there. Some desktops' notifications cannot be clicked at all: then open HearthSync
  yourself.
- **Choose…** opens the desktop's file chooser through its portal (xdg-desktop-portal with a GTK, GNOME or KDE
  backend; Hyprland's own portal has no file chooser).
- GNOME shows tray icons only with an AppIndicator extension. On Omarchy, the icon starts in the tray's drawer:
  hover its arrow to see it, and right-click the arrow to pin it. Without a tray, run HearthSync again to open its
  window.
- Hyprland tiles new windows. To float HearthSync's window, add a window rule for the class `HearthSync`, for
  example `windowrule = float, class:^(HearthSync)$` (the syntax depends on the Hyprland version). Omarchy's
  configuration is in Lua: add `o.window("HearthSync", { float = true })` to `~/.config/hypr/hyprland.lua`.
- If HearthSync does not start with the session, add the AppImage to the session's autostart (on Hyprland, an
  `exec-once` line).

## How syncing works

Each game client (Retail, Classic Era, Forever, ...) syncs on its own, in pieces: its settings (`WTF/Account`)
are one piece and every addon directory is another, so only what changed moves.

**Whoever plays wins.** When WoW starts on a computer, that computer holds the client (its "claim"); when you
quit, it uploads what changed, and your other computers download it while their game is closed. WoW allows one
game session per account at a time, so two computers can't both be playing: start on a second computer and it
takes over, and the first computer's session is kept as a spare copy. HearthSync watches the game itself, not
the Battle.net app, which can be signed in on several computers at once. A download checks again that WoW is
closed just before it changes anything, and every quarter second while it puts settings in: if WoW has started, it
stops, and the rest comes after you quit. A file finished within a quarter second of a check can still go in.

**Nothing is thrown away by accident.** Every kind of earlier state is kept, and all of them are in each
client's **History**, where any one can be loaded back (loading one keeps the version it replaces, so that can be
undone too):

- before a download replaces files, this computer saves them (its last 10 downloads, for as long as History is
  kept);
- an upload that replaces another keeps it as an *earlier upload*: the last 5, and the newest of each day for a
  week. Choose "1 month" in History to also keep the newest of each week for a month (the choice is the same on
  all your computers);
- sessions that didn't become the latest are *spare copies* (the last 5): one cut off by a newer login, or one
  overtaken by a quick hand-off;
- a backup you make stays until you replace or remove it.

To save space you can choose "Off" in History, which keeps no earlier versions after the next upload (only the latest
and your backup), or use **Clear history** to remove them at once. Either way, a bad sync can no longer be undone.

**Quick hand-offs.** Quit on one computer and start WoW on the other within a minute, and the second computer may
not have the first one's upload yet. Your session there still wins when you quit, but addons you didn't touch keep
the other computer's newer versions, and the other session is kept as a spare copy.

**Safety checks.**

- Downloads are verified against their fingerprints before anything is put into the game.
- If a computer's settings suddenly have far fewer files than the last upload (a reset UI, a fresh install: fewer
  than half, when the last upload held at least 20), HearthSync asks first: upload anyway, or download the latest
  instead.
- An addon removed on one computer isn't removed from the others, nor is a settings file: settings are laid over
  each computer's own, so one deleted here comes back with the next upload from another computer. Settings moved
  away to reset the UI (the WTF folder renamed) stay in the storage, and the ones WoW writes next meet the check
  above.
- A computer that crashed while playing stops holding the others after a day.
- `Config.wtf` (graphics and sound) never syncs, nor do the backups WoW keeps beside its files (`.bak`, `.old`).

**Ask first.** With "Ask before downloading" or "Ask before uploading" on, HearthSync shows what would change and
waits for your OK: Download or Upload in its window, or on the notification it shows (clicking the notification
opens the window). `hearthsync-cli sync --dry-run` shows the same without changing anything. On macOS the
notification's button shows when you point at it, or always with HearthSync's notifications set to Alerts.

**Notifications.** Uncheck "Show notifications" in Settings for no pop-ups: questions then wait in the window,
under Status, and what HearthSync did shows there and in the tray. Check for updates still answers when you use it.

**Direction.** Each computer chooses which way each client's changes go, with two boxes under the client:

- both checked (the default): it uploads its changes and downloads the other computers';
- "Upload changes made on this computer" unchecked: it only downloads. Changes made there aren't uploaded (and it
  doesn't count as playing), and each download replaces them, keeping copies of the replaced files on that
  computer;
- "Download changes from other computers" unchecked: it only uploads. Changes from the other computers aren't
  downloaded there; its uploads replace them, and the changes it didn't take are kept as spare copies.

One box always stays checked.

## Command line

`hearthsync-cli` comes with the app, for scripts and AI agents. It's next to `HearthSync.exe` in the install
directory on Windows, and at `/Applications/HearthSync.app/Contents/MacOS/hearthsync-cli` on macOS (not on the
PATH; call it by its full path or add it yourself). On Linux it is inside the AppImage, in `usr/bin` of what
`./HearthSync_*.AppImage --appimage-extract` unpacks. It works on the app's own settings, sign-ins and sync
records, so the two always agree; they take turns, never syncing at once.

    hearthsync-cli status                 # storage, sign-in, and each game client's state
    hearthsync-cli sync [client] [--yes]  # upload or download now, as the app would (WoW must be closed)
    hearthsync-cli backup <client>        # back up this computer's files
    hearthsync-cli sync --dry-run         # what a sync would upload or download; changes nothing
    hearthsync-cli history <client> [--keep week|month]  # every version that can be gone back to; how far back
    hearthsync-cli restore <client> [--version <id>] --yes  # load the backup, or a version from history
    hearthsync-cli remove-backup <client> --yes  # delete the backup
    hearthsync-cli download-instead <client> --yes  # much smaller settings held? get the latest instead
    hearthsync-cli remove <client> --yes         # delete what's uploaded for the client; its backup stays
    hearthsync-cli clients [enable|disable|both|download-only|upload-only <client>]
    hearthsync-cli storage [set <provider> [--dir <directory>]]
    hearthsync-cli sign-in | sign-out

Clients are named as in the window (`forever`, `retail`, `classic-era`). Every command takes `--json` and then
prints one JSON object on stdout. Commands that delete or overwrite need `--yes` (the window asks in a popup);
`--yes` on `sync` also approves what the "Ask before" settings would hold. Changing the storage or the clients
works only while the app isn't running (it keeps its settings in memory); change them in its window otherwise.

Exit codes: 0 done; 1 failed; 2 nothing could be done yet (WoW running, another computer playing, approval
needed, or the app is running for a settings change); 3 not set up (no settings, signed out, unknown client);
4 busy (the app is syncing right now; try again shortly).

## What HearthSync trusts

**Your storage.** What's in it is what your computers download, so whoever can write to it can change your addons
and settings on all of them: someone signed in to your account, or, for a shared directory, everyone with write
access to it. HearthSync checks that each download arrived whole, against its fingerprint, but a fingerprint can't
tell who made a file. A file found damaged is removed from the storage, for a computer that has the real one to put
back, but only while it's still the copy that was read. Google Drive can't remove a file only if it's unchanged, so
there HearthSync never puts new bytes in an addon file already stored: the copy read is the copy removed.

**What that's limited to.** On your computers, HearthSync only ever writes inside a client's `WTF/Account` and
`Interface/AddOns`, and, for a shared directory, inside its `HearthSync` folder there: a download that names any
other place is refused, links are never followed (see below), and files far larger than any HearthSync makes are
refused. Addons run inside WoW's addon sandbox, which has no access to your files or the network.

**Linked folders.** HearthSync never follows a link (a symlink, or a junction on Windows) inside what it syncs. An
addon folder that is a link or holds one, like a developer's working copy linked into AddOns, is left alone on that
computer as if unchecked: it isn't uploaded, a download never replaces it, and your other computers keep their own
copy. Its settings still sync. Inside `WTF/Account`, linked files and folders are skipped both ways. A client's
`AddOns`, `WTF` or `WTF/Account` folder may itself be a link, and is followed (a test client sharing another's
addons, or settings moved to another drive, say); clients sharing one folder that way take turns reading it and
putting downloads in it. Such a link leading nowhere (a drive not connected) stops that client's sync with a
message, rather than its addons looking deleted. Making an addon folder a link, or a link a folder again, while
HearthSync is syncing that client can leave the addon out of that one sync; the next one puts it back. In a shared directory, a link anywhere in the `HearthSync` folder
is refused as damage, and HearthSync writes there only new files, under names nobody can guess. A folder found where
HearthSync keeps a file is moved aside (its name ends in `.hearthsync-aside`) for you to remove, not deleted. These
checks cover what's in the folder when HearthSync looks: something changed at the very moment it reads or writes (a
folder swapped for a link, say) can slip past them. Keep a shared directory to your own computers.

**Cleanup across computers.** A stored file goes only once nothing uses it and six hours have passed. A computer about
to reuse a stored file for an upload or backup says so first, and cleanups leave announced files alone; each upload
and backup also checks its files afterwards and puts back any that are missing. A cleanup already under way when such
an upload or backup starts can, rarely, still remove one of its files after that check: an upload is repaired on the
next sync, and a backup can be made again.

**Backups from two computers.** Backups aren't coordinated between computers: if two overlap, the later one replaces
the other, and one found missing a file, which undoes itself, can then undo the other's. Back up on one computer at a
time.

**Sign-ins.** Google Drive lets HearthSync see only the files it made; OneDrive and Dropbox, only its app folder.
Sign-ins are kept in Windows' credential store, or on macOS and Linux in files in HearthSync's data folder that
only your user can read.

**Updates.** Each update is signed, and checked against HearthSync's public key before it installs; Windows builds
are code-signed as well, and Mac builds signed with a Developer ID and notarized by Apple.

## Development

    cargo test -p hearthsync-core

The app reads the Google OAuth client from `HEARTHSYNC_CLIENT_FILE` (the JSON from Google Cloud) in
development; release builds bake in `HEARTHSYNC_CLIENT_ID` / `HEARTHSYNC_CLIENT_SECRET`. `HEARTHSYNC_DATA`
moves the app's data folder; the app remembers it (`data-location.txt` in the default folder), so later
starts find it however they're launched.

    cargo run -p hearthsync-app

The settings window is its own program (`crates/hearthsync-window`, drawn with iced on the CPU): the app starts it
from beside its own executable when it's wanted and talks to it over stdin and stdout. The app's build wants the
programs it ships in `crates/hearthsync-app/binaries/` (`node scripts/build-sidecars.mjs` builds them there, and
`cargo tauri build` runs it), so a first run is:

    node scripts/build-sidecars.mjs && cargo build -p hearthsync-window && cargo run -p hearthsync-app

`HEARTHSYNC_WINDOW_TEST=<dir>` runs the window alone, answering its requests from `<dir>/<command>.json` and
playing `<dir>/script.txt` (see `crates/hearthsync-window/src/replay.rs`), which can take screenshots.

The CLI's hidden `dev` command drives the same engine by hand, with its own data and game directories:

    cargo run -p hearthsync-cli -- dev --client <client_secret.json> sign-in
    cargo run -p hearthsync-cli -- dev --client <client_secret.json> --flavour-dir <..._forever_> --data <dir> --machine PC status

## License

MIT, see [LICENSE](LICENSE). Includes the Marcellus font by Astigmatic, under the SIL Open Font License 1.1
([crates/hearthsync-window/assets/fonts/Marcellus-OFL.txt](crates/hearthsync-window/assets/fonts/Marcellus-OFL.txt)).

The storage icons are the services' own, used unmodified (Google Drive's resized). HearthSync is a fan project,
not made or endorsed by Blizzard Entertainment; World of Warcraft is a trademark of Blizzard Entertainment, Inc.
Google Drive is a trademark of Google Inc. OneDrive is a trademark of Microsoft. Dropbox is a trademark of
Dropbox, Inc. iCloud is a trademark of Apple Inc. Privacy policy: https://sememtac.github.io/HearthSync/privacy.html
Terms of service: https://sememtac.github.io/HearthSync/terms.html
