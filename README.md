# HearthSync

Keeps World of Warcraft settings in step between your computers (Windows and macOS), using your own
Google Drive as storage.

Each machine chooses what it syncs; everything is on by default: `WTF/Account` (every addon's settings,
each character's enabled addons) and the addon folders, with any addon left out on request. What a machine
doesn't sync it neither downloads nor drops from Drive, so the other machines keep getting it. `Config.wtf`
never syncs; it holds each machine's graphics settings.

On Drive a sync is a small head file listing its pieces: one zip for the settings and one per addon folder,
each named by the hash of its files. A session uploads only the pieces that changed (usually just the
settings), and the other machine downloads only those.

Whoever logs in wins: a WoW account can only play on one machine at a time, so the machine where WoW
starts claims the settings and uploads them when the game exits. The other machines download them while
their game is closed. A session cut off by a newer login elsewhere is kept on Drive as a superseded copy.
Every download backs up the local files first, and nothing is ever deleted on the other machine.

Status: the sync core, Google sign-in, Drive storage and a test CLI work; the tray app is next.

    cargo test -p hearthsync-core
    cargo run -p hearthsync-cli -- --client <client_secret.json> sign-in
    cargo run -p hearthsync-cli -- --client <client_secret.json> --flavour-dir <..._forever_> --data <dir> --machine PC status
