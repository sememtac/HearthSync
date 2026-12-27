//! `hearthsync-cli dev ...`: the developer's tool, hidden from --help. It drives the sync engine by hand with
//! its own data directory, game directory and machine name, against Google Drive (an OAuth client file), a
//! directory standing in for storage, or OneDrive/Dropbox. Used for HearthSync's two-computer tests.
//!
//!     hearthsync-cli dev --client <client_secret.json> sign-in
//!     hearthsync-cli dev --client <client_secret.json> --flavour-dir <..._forever_> --data <dir> --machine PC status
//!     hearthsync-cli dev --remote <dir> --flavour-dir <..._forever_> --data <dir> --machine PC idle
//!     hearthsync-cli dev --provider onedrive|dropbox sign-in   (then the same commands with --provider)

use anyhow::{Context, Result};
use clap::Subcommand;
use hearthsync_cloud::dropbox::Dropbox;
use hearthsync_cloud::onedrive::OneDrive;
use hearthsync_core::game;
use hearthsync_core::storage::Provider;
use hearthsync_core::sync::{Engine, FolderRemote, Machine, Options, Remote};
use hearthsync_drive::auth::{self, Client, Tokens};
use hearthsync_drive::drive::DriveRemote;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Another provider instead of Google Drive: onedrive or dropbox.
    #[arg(long, conflicts_with_all = ["client", "remote"])]
    provider: Option<String>,
    /// The Google OAuth client file; syncs through Google Drive.
    #[arg(long, conflicts_with = "remote")]
    client: Option<PathBuf>,
    /// A folder standing in for Google Drive.
    #[arg(long)]
    remote: Option<PathBuf>,
    #[arg(long)]
    flavour_dir: Option<PathBuf>,
    #[arg(long)]
    data: Option<PathBuf>,
    #[arg(long)]
    machine: Option<String>,
    /// Don't sync WTF/Account (addon settings, enabled-addon lists).
    #[arg(long)]
    no_settings: bool,
    /// Don't sync addon folders.
    #[arg(long)]
    no_addons: bool,
    /// Addon folders to leave out, comma-separated.
    #[arg(long, value_delimiter = ',')]
    exclude: Vec<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, PartialEq)]
pub enum Command {
    /// Sign in to Google in the browser.
    SignIn,
    /// Forget the stored Google sign-in.
    SignOut,
    /// What would be synced, and this machine's sync state. Changes nothing.
    Status,
    /// WoW started on this machine.
    Launch,
    /// WoW exited on this machine.
    Exit,
    /// WoW is closed: pull, or upload a session the app missed.
    Idle,
    /// Delete every file of a flavour (e.g. _classic_) from Google Drive. Local files are untouched.
    /// Delete the whole HearthSync folder from Google Drive. Local files are untouched.
    DeleteEverything {
        /// Only list the files that would be deleted.
        #[arg(long)]
        dry_run: bool,
    },
    Forget {
        flavour: String,
        /// Only list the files that would be deleted.
        #[arg(long)]
        dry_run: bool,
    },
}

fn run<R: Remote>(args: Args, remote: R) -> Result<()> {
    let flavour_dir = args.flavour_dir.context("--flavour-dir is required")?;
    let machine = args.machine.context("--machine is required")?;
    let flavour = flavour_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let options = Options { settings: !args.no_settings, addons: !args.no_addons, excluded_addons: args.exclude, upload: true, download: true };
    let engine = Engine {
        remote,
        flavour,
        flavour_dir,
        data_dir: args.data.context("--data is required")?,
        me: Machine { id: format!("cli-{machine}"), name: machine },
        options,
        progress: None,
        gc_grace: hearthsync_core::sync::GC_GRACE,
    };
    match args.command {
        Command::Status => {
            println!("flavour {}  WoW running: {}", engine.flavour, game::wow_running(&engine.flavour_dir));
            println!("options {:?}", engine.options);
            let local = engine.local()?;
            let marker = engine.marker()?;
            let head = engine.remote.head(&engine.flavour)?;
            let remote = head.sync.as_ref().map(|s| s.pieces.clone()).unwrap_or_default();
            println!("{} local pieces, {} in the head", local.len(), remote.len());
            for (key, hash) in &local {
                let state = match (remote.get(key), marker.synced.get(key)) {
                    (Some(r), _) if r == hash => "same",
                    (_, Some(s)) if s == hash => "remote changed",
                    _ => "changed here",
                };
                println!("  {key:40} {}  {state}", &hash[..10]);
            }
            println!("claim {:?}", head.claim);
        }
        Command::Launch => println!("{:?}", engine.launch()?),
        Command::Exit => println!("{:?}", engine.exit()?),
        Command::Idle => println!("{:?}", engine.idle()?),
        Command::SignIn | Command::SignOut | Command::Forget { .. } | Command::DeleteEverything { .. } => unreachable!(),
    }
    Ok(())
}

pub fn main(args: Args) -> Result<()> {
    if let Some(id) = args.provider.clone() {
        let provider: Box<dyn Provider> = match id.as_str() {
            "onedrive" => Box::new(OneDrive::new()),
            "dropbox" => Box::new(Dropbox::new()),
            other => anyhow::bail!("unknown provider {other}"),
        };
        match &args.command {
            Command::SignIn => {
                provider.sign_in()?;
                println!("signed in to {}", provider.name());
                return Ok(());
            }
            Command::SignOut => return provider.sign_out(),
            Command::Forget { flavour, .. } => {
                provider.storage()?.delete_flavour(flavour)?;
                println!("deleted {flavour} from {}", provider.name());
                return Ok(());
            }
            _ => {}
        }
        let storage = provider.storage()?;
        return run(args, &*storage);
    }
    if args.command == Command::SignOut {
        return auth::sign_out();
    }
    if let Some(path) = args.client.clone() {
        let client = Client::from_json_file(&path)?;
        if args.command == Command::SignIn {
            auth::sign_in(&client)?;
            println!("signed in");
            return Ok(());
        }
        if let Command::DeleteEverything { dry_run } = &args.command {
            let remote = DriveRemote::new(Tokens::new(client));
            if *dry_run {
                let files = remote.all_files()?;
                let total: u64 = files.iter().map(|(_, s)| s).sum();
                for (name, size) in files.iter().filter(|(n, _)| !n.contains("/pieces/")) {
                    println!("{size:>10}  {name}");
                }
                let pieces = files.iter().filter(|(n, _)| n.contains("/pieces/")).count();
                println!("(+ {pieces} pieces) {} files, {:.1} MB would be deleted", files.len(), total as f64 / 1e6);
                return Ok(());
            }
            println!("deleted the HearthSync folder ({} files)", remote.delete_everything()?);
            return Ok(());
        }
        if let Command::Forget { flavour, dry_run } = &args.command {
            let remote = DriveRemote::new(Tokens::new(client));
            if *dry_run {
                let files = remote.flavour_files(flavour)?;
                for (name, size) in &files {
                    println!("{size:>10}  {name}");
                }
                let total: u64 = files.iter().map(|(_, s)| s).sum();
                println!("{} files, {:.1} MB would be deleted", files.len(), total as f64 / 1e6);
                return Ok(());
            }
            let deleted = remote.forget(flavour)?;
            println!("deleted {deleted} files of {flavour} from Google Drive");
            return Ok(());
        }
        return run(args, DriveRemote::new(Tokens::new(client)));
    }
    let remote = args.remote.clone().context("give --client (Google Drive) or --remote (a folder)")?;
    run(args, FolderRemote(remote))
}
