//! mv-telegram: MTProto transport abstraction, upload/download engines,
//! flood-wait governors, and the full in-memory mock transport with fault
//! injection (SRD §9, §20). Live Telegram runs behind `--features live-telegram`.

pub mod engine;
pub mod governor;
pub mod mock;
pub mod transport;
pub mod types;
pub mod error;

pub use engine::{download_aligned_ranges, upload_engine, UploadJobState};
pub use error::TelegramError;
pub use governor::{GovernorDiagnostics, GovernorWaitError, ReadPriority, TelegramGovernor};
pub use mock::MockTransport;
pub use transport::{TelegramTransport, UploadJournalSink};
pub use types::{ChannelRef, ChannelRights, DialogChannel, DocumentRef, UploadedDocument};

#[cfg(feature = "live-telegram")]
pub mod live;
#[cfg(feature = "live-telegram")]
pub use live::{LiveConfig, LiveTransport, LoginStep};
#[cfg(feature = "live-telegram")]
pub use grammers_client::SignInError;
