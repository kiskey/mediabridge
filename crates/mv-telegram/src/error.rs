//! Typed error taxonomy for the Telegram layer (SRD §18.1).

use thiserror::Error;

#[derive(Debug, Error, Clone)]
pub enum TelegramError {
    #[error("FLOOD_WAIT: wait {wait_s}s")]
    FloodWait { wait_s: i32 },
    #[error("FLOOD_PREMIUM_WAIT: speed-capped (non-premium account), wait {wait_s}s")]
    SpeedCapped { wait_s: i32 },
    #[error("FILE_REFERENCE_EXPIRED")]
    FileReferenceExpired,
    #[error("FILE_MIGRATE_X: file lives on DC {dc}")]
    Migrate { dc: i32 },
    #[error("CDN redirect (upload.fileCdnRedirect)")]
    CdnRedirect,
    #[error("upload part error {code}")]
    UploadPart { code: String },
    #[error("CHANNEL_PRIVATE / access denied")]
    ChannelAccessDenied,
    #[error("channel join limit reached")]
    ChannelJoinLimit,
    #[error("missing message {message_id}")]
    MissingMessage { message_id: i64 },
    #[error("document size mismatch: expected {expected}, got {got}")]
    SizeMismatch { expected: u64, got: u64 },
    #[error("part {part} missing (FILE_PART_X_MISSING)")]
    PartMissing { part: u32 },
    #[error("FILE_PARTS_INVALID / FILE_ID_INVALID: temporary upload state lost")]
    PartsInvalid,
    #[error("truncated part data")]
    TruncatedPart,
    #[error("network: {0}")]
    Network(String),
    #[error("timeout after {0}s")]
    Timeout(u64),
    #[error("not logged in")]
    NotLoggedIn,
    #[error("cancelled")]
    Cancelled,
    #[error("deadline exceeded")]
    DeadlineExceeded,
    #[error("background work yielded to foreground playback (retry later)")]
    BackgroundYielded,
    #[error("other: {0}")]
    Other(String),
}

impl TelegramError {
    pub fn is_retriable(&self) -> bool {
        matches!(
            self,
            TelegramError::FloodWait { .. }
                | TelegramError::SpeedCapped { .. }
                | TelegramError::FileReferenceExpired
                | TelegramError::Migrate { .. }
                | TelegramError::CdnRedirect
                | TelegramError::PartMissing { .. }
                | TelegramError::Network(_)
                | TelegramError::Timeout(_)
                | TelegramError::MissingMessage { .. }
        )
    }

    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            TelegramError::ChannelAccessDenied
                | TelegramError::PartsInvalid
                | TelegramError::TruncatedPart
        )
    }
}

/// Map a raw Telegram RPC error string into the typed taxonomy.
pub fn map_rpc_error(code: &str) -> TelegramError {
    let code = code.trim();
    if let Some(rest) = code.strip_prefix("FLOOD_PREMIUM_WAIT_") {
        return TelegramError::SpeedCapped { wait_s: rest.parse().unwrap_or(0) };
    }
    if let Some(rest) = code.strip_prefix("FLOOD_WAIT_") {
        return TelegramError::FloodWait { wait_s: rest.parse().unwrap_or(0) };
    }
    if let Some(rest) = code.strip_prefix("FILE_MIGRATE_") {
        return TelegramError::Migrate { dc: rest.parse().unwrap_or(0) };
    }
    if let Some(rest) = code.strip_prefix("FILE_PART_") {
        if let Some(num) = rest.strip_suffix("_MISSING") {
            if let Ok(p) = num.parse::<u32>() {
                return TelegramError::PartMissing { part: p };
            }
        }
    }
    match code {
        "FILE_REFERENCE_EXPIRED" | "FILE_REFERENCE_INVALID" => TelegramError::FileReferenceExpired,
        "FILE_PART_INVALID" | "FILE_PART_SIZE_CHANGED" | "FILE_PART_TOO_BIG" | "FILE_PARTS_INVALID" => {
            TelegramError::UploadPart { code: code.to_string() }
        }
        "CHANNEL_PRIVATE" | "CHANNEL_PUBLIC_GROUP_NA" | "CHAT_WRITE_FORBIDDEN" => {
            TelegramError::ChannelAccessDenied
        }
        "CHANNELS_TOO_MUCH" => TelegramError::ChannelJoinLimit,
        "FILE_ID_INVALID" => TelegramError::PartsInvalid,
        other => TelegramError::Other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flood_wait_mapping() {
        let e = map_rpc_error("FLOOD_WAIT_42");
        assert!(matches!(e, TelegramError::FloodWait { wait_s: 42 }));
        assert!(e.is_retriable());
        let e = map_rpc_error("FLOOD_PREMIUM_WAIT_100");
        assert!(matches!(e, TelegramError::SpeedCapped { wait_s: 100 }));
        let e = map_rpc_error("FILE_MIGRATE_2");
        assert!(matches!(e, TelegramError::Migrate { dc: 2 }));
        let e = map_rpc_error("FILE_PART_7_MISSING");
        assert!(matches!(e, TelegramError::PartMissing { part: 7 }));
        assert!(map_rpc_error("CHANNEL_PRIVATE").is_permanent());
        assert!(!map_rpc_error("CHANNEL_PRIVATE").is_retriable());
    }
}
