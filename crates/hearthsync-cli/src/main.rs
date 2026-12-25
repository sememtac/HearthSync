//! Drives the sync core by hand, against Google Drive or a folder standing in for it.
//!
//!     hearthsync --client <client_secret.json> sign-in
//!     hearthsync --client <client_secret.json> --flavour-dir <..._forever_> --data <dir> --machine PC status
//!     hearthsync --remote <dir> --flavour-dir <..._forever_> --data <dir> --machine PC idle

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use hearthsync_core::sync::{Engine, FolderRemote, Machine, Remote};
use hearthsync_core::{curseforge, game};
use hearthsync_drive::auth::{self, Client, Tokens};
use hearthsync_drive::drive::DriveRemote;
use std::path::PathBuf;

#[derive(Parser)]
struct Args {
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
    /// Addon folders to carry, comma-separated; default: the ones CurseForge doesn't manage.
    #[arg(long, value_delimiter = ',')]
    addons: Option<Vec<String>>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, PartialEq)]
enum Command {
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
}

fn run<R: Remote>(args: Args, remote: R) -> Result<()> {
    let flavour_dir = args.flavour_dir.context("--flavour-dir is required")?;
    let machine = args.machine.context("--machine is required")?;
    let flavour = flavour_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let addons = match args.addons {
        Some(list) => list,
        None => {
            let all = game::addon_folders(&flavour_dir)?;
            let managed = curseforge::instances_file().and_then(|f| curseforge::managed_folders(&f, &flavour_dir));
            curseforge::unmanaged(&all, managed.as_ref())
        }
    };
    let engine = Engine {
        remote,
        flavour,
        flavour_dir,
        data_dir: args.data.context("--data is required")?,
        me: Machine { id: format!("cli-{machine}"), name: machine },
        addons,
    };
    match args.command {
        Command::Status => {
            let files = game::collect(&engine.flavour_dir, &engine.addons)?;
            let bytes: u64 = files.iter().filter_map(|(_, p)| p.metadata().ok()).map(|m| m.len()).sum();
            println!("flavour {}  WoW running: {}", engine.flavour, game::wow_running(&engine.flavour_dir));
            println!("addon folders carried ({}): {}", engine.addons.len(), engine.addons.join(", "));
            println!("{} files, {:.1} MB, hash {}", files.len(), bytes as f64 / 1e6, &game::content_hash(&files)?[..12]);
            println!("marker {:?}", engine.marker()?);
            println!("head {:?}", engine.remote.head(&engine.flavour)?);
        }
        Command::Launch => println!("{:?}", engine.launch()?),
        Command::Exit => println!("{:?}", engine.exit()?),
        Command::Idle => println!("{:?}", engine.idle()?),
        Command::SignIn | Command::SignOut => unreachable!(),
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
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
        return run(args, DriveRemote::new(Tokens::new(client)));
    }
    let remote = args.remote.clone().context("give --client (Google Drive) or --remote (a folder)")?;
    run(args, FolderRemote(remote))
}
