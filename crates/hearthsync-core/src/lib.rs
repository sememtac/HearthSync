//! HearthSync's core: what to sync from a WoW install, the pieces a sync is stored in, and the rule for
//! which machine's settings win. No UI and no Google code; the app and the CLI sit on top.

pub mod cancel;
pub mod errors;
pub mod folder;
pub mod game;
pub mod newfile;
pub mod pieces;
pub mod storage;
pub mod sync;
