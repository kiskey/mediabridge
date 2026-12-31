//! K.7 error mapping: every FFI error carries
//! `{ domain, code, kind, detail, retriable }`, mirroring the CLI
//! `error: code=… kind=… detail=…` contract and exit-code semantics
//! (0 ok / 1 usage / 2 runtime / 3 verification / 4 network / 5 config).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FfiError {
    pub domain: String,
    pub code: String,
    /// "usage"|"runtime"|"verification"|"network"|"config"
    pub kind: String,
    pub detail: String,
    pub retriable: bool,
}

impl FfiError {
    pub fn usage(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { domain: "mv".into(), code: code.into(), kind: "usage".into(), detail: detail.into(), retriable: false }
    }
    pub fn runtime(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { domain: "mv".into(), code: code.into(), kind: "runtime".into(), detail: detail.into(), retriable: false }
    }
    pub fn verification(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { domain: "mv".into(), code: code.into(), kind: "verification".into(), detail: detail.into(), retriable: false }
    }
    pub fn network(code: impl Into<String>, detail: impl Into<String>, retriable: bool) -> Self {
        Self { domain: "net".into(), code: code.into(), kind: "network".into(), detail: detail.into(), retriable }
    }
    pub fn config(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { domain: "cfg".into(), code: code.into(), kind: "config".into(), detail: detail.into(), retriable: false }
    }
}

impl std::fmt::Display for FfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "error: code={} kind={} detail={}", self.code, self.kind, self.detail)
    }
}

impl std::error::Error for FfiError {}

impl From<anyhow::Error> for FfiError {
    fn from(e: anyhow::Error) -> Self {
        // Prefer typed downcasts instead of substring heuristics (B-28).
        if let Some(tg) = e.downcast_ref::<mv_telegram::TelegramError>() {
            return Self::from(tg.clone());
        }
        if let Some(db) = e.downcast_ref::<rusqlite::Error>() {
            return Self::runtime("E_DB", format!("database: {db}"));
        }
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            return Self::runtime("E_IO", format!("io: {io}"));
        }
        if let Some(te) = e.downcast_ref::<toml::de::Error>() {
            return Self::config("E_PARSE", format!("{te}"));
        }
        if let Some(id_err) = e.downcast_ref::<mv_identity::IdentityError>() {
            return match id_err {
                mv_identity::IdentityError::EmptyPassphrase => Self::usage("E_PASSPHRASE", format!("{id_err}")),
                mv_identity::IdentityError::BadBackup(_) => Self::verification("AUTH_FAILED", format!("{id_err}")),
                _ => Self::runtime("E_IDENTITY", format!("{id_err}")),
            };
        }
        if let Some(ffi) = e.downcast_ref::<FfiError>() {
            return ffi.clone();
        }
        Self::runtime("E_RUNTIME", format!("{e:#}"))
    }
}

impl From<rusqlite::Error> for FfiError {
    fn from(e: rusqlite::Error) -> Self {
        Self::runtime("E_DB", format!("database: {e}"))
    }
}

impl From<std::io::Error> for FfiError {
    fn from(e: std::io::Error) -> Self {
        Self::runtime("E_IO", format!("io: {e}"))
    }
}

impl From<mv_telegram::TelegramError> for FfiError {
    fn from(e: mv_telegram::TelegramError) -> Self {
        use mv_telegram::TelegramError as T;
        match &e {
            T::FloodWait { wait_s } => Self::network("FLOOD_WAIT", format!("Telegram is rate-limiting this account — wait {wait_s}s"), false),
            T::SpeedCapped { wait_s } => Self::network("FLOOD_PREMIUM_WAIT", format!("Download speed capped (non-premium account) — waiting {wait_s}s"), false),
            T::FileReferenceExpired => Self::network("FILE_REFERENCE_EXPIRED", "file reference expired (refreshing)".to_string(), true),
            T::Migrate { dc } => Self::network("FILE_MIGRATE_X", format!("file lives on datacenter {dc}"), true),
            T::ChannelAccessDenied => Self::runtime("CHANNEL_PRIVATE", "channel is not accessible with this account".to_string()),
            T::ChannelJoinLimit => Self::runtime("CHANNEL_JOIN_LIMIT", "Telegram channel join limit reached".to_string()),
            T::PartMissing { part } => Self::network("FILE_PART_X_MISSING", format!("part {part} missing from Telegram (re-fetching)"), true),
            T::NotLoggedIn => Self::runtime("NOT_LOGGED_IN", "no Telegram session — sign in first".to_string()),
            T::Timeout(s) => Self::network("TIMEOUT", format!("request timed out after {s}s"), true),
            T::Network(d) => Self::network("E_NETWORK", d.clone(), true),
            T::SizeMismatch { expected, got } => Self::verification("SIZE_MISMATCH", format!("document size mismatch: expected {expected}, got {got}")),
            T::Cancelled => Self::runtime("CANCELLED", "cancelled"),
            other => Self::runtime("E_TELEGRAM", format!("{other}")),
        }
    }
}

pub type FfiResult<T> = Result<T, FfiError>;

pub fn map_anyhow<T>(r: anyhow::Result<T>) -> FfiResult<T> {
    r.map_err(FfiError::from)
}
