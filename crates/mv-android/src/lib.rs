//! mv-android: Rust→Android FFI layer (ANDROID_UI_REQUIREMENTS.md Section K).
//!
//! Architecture (§K.2): one shared FFI crate consumed by both Android apps,
//! exposing a *core-per-app-instance* model. Kotlin owns screens, SAF,
//! notifications and the player; the Rust cores own identity, crypto,
//! Telegram transport, retry, scheduling, journaling, catalog state, caching
//! and all engine business logic (constraint 2).
//!
//! Threading contract (§K.1/K.2):
//! - Both `MediaVaultCore` and `StreamBridgeCore` are held behind `Arc` in the
//!   JNI field (`nativePtr`). Each JNI shim clones the `Arc` and drops the JNI
//!   field guard immediately before invoking core methods, so `job_cancel`,
//!   `job_list`, `job_show`, `serve_status`, and `telemetry` remain responsive
//!   while `publish_start` or `discover_now` runs.
//! - K.1 SQLite ordering: when compiled with `live-telegram`, `init()`
//!   always initializes `grammers_session::storages::SqliteSession` (libsql)
//!   BEFORE opening/migrating the rusqlite DB — even on first launch before
//!   `api_id`/`api_hash` are entered — preventing the libsql/rusqlite symbol
//!   initialization collision on first-time Telegram sign-in.
//!
//! Every FFI error is [`FfiError`] `{ domain, code, kind, detail, retriable }`
//! mirroring the CLI `error: code=… kind=… detail=…` contract (§K.7); UI copy
//! mapping is Section H of the requirements doc.

pub mod error;
pub mod mvcore;
pub mod sbcore;
#[doc(hidden)]
pub mod test_support;
pub mod types;
pub mod settings_contract;

#[cfg(feature = "jni")]
pub mod jni;

pub use error::FfiError;
pub use mvcore::MediaVaultCore;
pub use sbcore::StreamBridgeCore;
pub use types::*;

use std::sync::atomic::{AtomicBool, Ordering};

static SQLITE_ORDER_LIBSQL_FIRST: AtomicBool = AtomicBool::new(false);

/// K.1 ordering checkpoint: records whether a live transport (libsql session)
/// was initialized before the first rusqlite open in this process.
pub fn mark_libsql_initialized_first() {
    SQLITE_ORDER_LIBSQL_FIRST.store(true, Ordering::SeqCst);
}

/// Returns `true` if the process initialized a live grammers/libsql transport
/// before opening its rusqlite database (K.1).
pub fn libsql_initialized_first() -> bool {
    SQLITE_ORDER_LIBSQL_FIRST.load(Ordering::SeqCst)
}

/// K.1 ordering helper invoked at core `init()` entry. Returns whether this
/// build has `live-telegram` enabled.
pub fn sqlite_init_order_checkpoint() -> bool {
    cfg!(feature = "live-telegram")
}

