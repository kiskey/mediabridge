//! Core transport types (SRD §20).

use serde::{Deserialize, Serialize};

/// A resolved-or-joined private channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRef {
    /// Telegram numeric id (negative, -100… form as a hint, not identity).
    pub channel_id: i64,
    /// The invite hash used to reach it (t.me/+… or +hash).
    pub invite_hash: String,
    /// Optional human label (registry label / configured label).
    pub label: Option<String>,
}

/// A Telegram document location (perishable reference included).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRef {
    pub channel_id: i64,
    pub message_id: i64,
    pub document_id: String, // stringified i64
    pub access_hash: String, // stringified i64 as returned by MTProto
    pub file_reference: String, // base64, perishable (SRD §9.5)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedDocument {
    pub channel_id: i64,
    pub message_id: i64,
    pub document_id: String,
    pub access_hash: String,
    pub file_reference_b64: String,
    pub size: u64,
}
