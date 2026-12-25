//! Drives the sync core by hand, against a folder standing in for Google Drive.
//!
//!     hearthsync --flavour-dir <..._forever_> --remote <dir> --data <dir> --machine PC status|launch|exit|idle

use anyhow::Result;
use clap::{Parser, Subcommand};
use hearthsync_core::sync::{Engine, FolderRemote, Machine, Remote};
use hearthsync_core::{curseforge, game};
use std::path::PathBuf;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    flavour_dir: PathBuf,
    #[arg(long)]
    remote: PathBuf,
    #[arg(long)]
    data: PathBuf,
    #[arg(long)]
    machine: String,
    /// Addon folders to carry, comma-separated; default: the ones CurseForge doesn't manage.
    #[arg(long, value_delimiter = ',')]
    addons: Option<Vec<String>>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// What would be synced, and this machine's sync state. Changes nothing.
    Status,
    /// WoW started on this machine.
    Launch,
    /// WoW exited on this machine.
    Exit,
    /// WoW is closed: pull, or upload a session the app missed.
    Idle,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let flavour = args.flavour_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let addons = match args.addons {
        Some(list) => list,
        None => {
            let all = game::addon_folders(&args.flavour_dir)?;
            let managed =
                curseforge::instances_file().and_then(|f| curseforge::managed_folders(&f, &args.flavour_dir));
            curseforge::unmanaged(&all, managed.as_ref())
        }
    };
    let engine = Engine {
        remote: FolderRemote(args.remote),
        flavour,
        flavour_dir: args.flavour_dir,
        data_dir: args.data,
        me: Machine { id: format!("cli-{}", args.machine), name: args.machine },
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
    }
    Ok(())
}
