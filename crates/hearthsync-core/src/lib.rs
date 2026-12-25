//! HearthSync's core: what to sync from a WoW install, the single-file bundle, and the rule for which
//! machine's settings win. No UI and no Google code; the app and the CLI sit on top.

pub mod bundle;
pub mod curseforge;
pub mod game;
pub mod sync;
