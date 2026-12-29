//! Core transport types (SRD §20).

use serde::{Deserialize, Serialize};

/// Review 3.0 §6.3: a normalized dialog/channel descriptor returned by
/// [`TelegramTransport::list_dialog_channels`]. Never carries the Telegram
/// `access_hash` — that stays transport-internal state in Rust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogChannel {
    /// Telegram numeric channel id (bare, positive form as returned by MTProto).
    pub channel_id: i64,
    /// Visible channel title (best available).
    pub title: String,
    /// Public @username, when the channel has one.
    pub username: Option<String>,
    /// `broadcast` | `supergroup` | `group`.
    pub peer_type: String,
    /// Best-effort writability hint from dialog metadata (creator/admin or a
    /// non-broadcast group). The authoritative check is the per-role
    /// rights test performed separately by the core.
    pub can_post_hint: bool,
}

/// Review 3.0 §6.4 / follow-up audit §4.2: result of a real server-side
/// rights check. Fail-closed contract: `can_post` is only ever `true` after
/// POSITIVE server-side evidence. `unknown = true` means the check itself
/// failed (timeout, RPC error, unresolved peer) and must be shown as
/// "needs attention" — never as a permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRights {
    /// Telegram resolved the peer with the logged-in account.
    pub accessible: bool,
    /// The account has the required write permission (positive evidence only).
    pub can_post: bool,
    /// The check could not be completed — do not interpret as a permission.
    pub unknown: bool,
}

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

