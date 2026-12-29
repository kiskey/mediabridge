//! mediavault: publisher application library (CLI in main.rs).
//!
//! Pipeline (SRD §13.1): resolve → hash → parse metadata → confirm → allocate
//! → encrypt+pack → assign channels → upload+verify → manifest → catalog →
//! bootstrap. The upload journal (SQLite) is the authoritative state machine.

pub mod config;
pub mod pipeline;
pub mod publishers;

pub use config::Config;
pub use pipeline::publish_path;

