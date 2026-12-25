# HearthSync

Keeps World of Warcraft settings in step between your computers (Windows and macOS), using your own
Google Drive as storage.

One sync is one file per game flavour: `WTF/Account` (every addon's settings, each character's enabled
addons) plus the addon folders you pick, by default the ones the CurseForge app doesn't manage.
`Config.wtf` never syncs; it holds each machine's graphics settings.

Whoever logs in wins: a WoW account can only play on one machine at a time, so the machine where WoW
starts claims the settings and uploads them when the game exits. The other machines download them while
their game is closed. A session cut off by a newer login elsewhere is kept on Drive as a superseded copy.
Every download backs up the local files first, and nothing is ever deleted on the other machine.

Status: the sync core and a test CLI work; Google sign-in, Drive storage and the tray app are next.

    cargo test -p hearthsync-core
    cargo run -p hearthsync-cli -- --flavour-dir <..._forever_> --remote <dir> --data <dir> --machine PC status
