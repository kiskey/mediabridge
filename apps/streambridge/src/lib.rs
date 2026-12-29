//! streambridge: consumer application library (SRD §14).
//! sync = discovery → verification → catalog; serve = media + Stremio add-on.

pub mod coalesce;
pub mod config;
pub mod directory;
pub mod nostr;
pub mod sync;
pub mod serve;

pub use config::Config;
pub use serve::BridgeCore;

