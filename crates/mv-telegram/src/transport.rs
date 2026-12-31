
//! TelegramTransport trait (SRD §20) + journal sink.

use crate::error::TelegramError;
use crate::types::{ChannelRef, DialogChannel, DocumentRef, UploadedDocument};
use async_trait::async_trait;

/// Durable per-part acknowledgment sink (backed by the MediaVault SQLite
/// upload journal, SRD §9.4 / §13.2).
pub trait UploadJournalSink: Send + Sync {
    /// Record that part `part` of this object upload was acked by Telegram.
    /// Parts may be acked OUT OF ORDER (parallel part sends, SRD v3.6 §9.4.1);
    /// sinks must tolerate arbitrary order (the SQLite sink keeps a bitmap).
    fn ack_part(&self, file_id: i64, part: u32);
    /// Record the transition to posting the document message.
    fn note_state(&self, state: &str);
    /// Record the final document coordinates (idempotent).
    fn note_uploaded(&self, doc: &UploadedDocument);
    /// Retrieve the persisted file_id for resume (None = fresh upload).
    fn resume_file_id(&self) -> Option<i64>;
    /// Retrieve the next unconfirmed part for resume (contiguous-prefix view
    /// of the ack bitmap; used only for diagnostics).
    fn resume_next_part(&self) -> u32;
    /// v3.6 (review §2C): the set of parts NOT yet acked for this upload,
    /// computed from the durable ack bitmap. Default = all parts (fresh).
    fn resume_missing_parts(&self, total_parts: u32) -> Vec<u32> {
        (0..total_parts).collect()
    }
    /// v3.6 (review §3): the persisted document coordinates of a FINALIZED
    /// upload, if any. Lets a crashed publish reuse the uploaded document
    /// instead of posting a duplicate (MV-102). Default = None.
    fn resume_uploaded(&self) -> Option<UploadedDocument> {
        None
    }
    /// U2: discard stale upload session state (file_id, ack bitmap, posted doc)
    /// so a fresh upload session can start after FILE_ID_INVALID / missing parts.
    fn reset_session(&self) {}
    /// U9: persist the 64-bit random_id chosen for SendMedia finalization so retries stay idempotent.
    fn note_random_id(&self, _random_id: i64) {}
    /// U9: retrieve the persisted 64-bit random_id for SendMedia finalization, if any.
    fn resume_random_id(&self) -> Option<i64> {
        None
    }
}

#[async_trait]
pub trait TelegramTransport: Send + Sync {
    /// 3.9 (audit §4.1 completed): the ACCOUNT-WIDE governor this transport
    /// enforces internally on every Telegram RPC it issues. `None` (the
    /// default) = the transport is ungoverned (mocks; callers gate
    /// externally). A `Some(_)` transport self-governs: callers MUST skip
    /// their own external gating to avoid double admission, and cooldowns
    /// learned by any traffic through this transport (discovery, sync,
    /// playback, refresh) apply to every other caller sharing it.
    fn account_governor(&self) -> Option<std::sync::Arc<crate::governor::TelegramGovernor>> {
        None
    }

    /// Interactive login (phone → code → optional 2FA). Implemented only by
    /// the live transport; the mock reports NotLoggedIn.
    async fn login(&mut self, phone: &str, code: &str, password: &str) -> Result<(), TelegramError>;
    /// Resolve the peer if already a member; otherwise join via invite hash
    /// (SRD §9.2: resolve-then-join; public channels are rejected).
    async fn resolve_or_join_channel(&self, invite_hash: &str) -> Result<ChannelRef, TelegramError>;
    /// v3.6 (review §2A): begin (or resume) a multipart upload session.
    /// `file_id` is engine-chosen (random, or the journal's resumed id);
    /// transports MAY return a DIFFERENT file_id — e.g. the mock's
    /// server-side-staging-loss fault restarts with a fresh id. Must not
    /// perform network IO on the live transport (it only validates shape).
    async fn begin_upload(
        &self,
        file_id: i64,
        resumed: bool,
        size: u64,
        part_size: u32,
    ) -> Result<i64, TelegramError>;
    /// v3.6 (review §2A): send ONE part. `big` selects
    /// `upload.saveBigFilePart` (>10 MB sessions) vs `upload.saveFilePart`.
    /// Retries, flood handling and parallelism live in the engine, NOT here.
    async fn send_upload_part(
        &self,
        file_id: i64,
        part: i32,
        total_parts: i32,
        bytes: Vec<u8>,
        big: bool,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<(), TelegramError>;
    /// v3.6 (review §2A): after ALL parts are acked, post the document
    /// message and return its coordinates. `md5_hex` is the engine-computed
    /// md5 over the full plaintext part stream (small files only; empty
    /// string for big files). `random_id` is a persistent 64-bit idempotency key (U9).
    #[allow(clippy::too_many_arguments)]
    async fn finalize_upload(
        &self,
        channel: &ChannelRef,
        file_id: i64,
        total_parts: i32,
        big: bool,
        md5_hex: &str,
        random_id: i64,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<UploadedDocument, TelegramError>;
    /// Fetch `length` bytes at `offset` (pre-aligned by the engine: offset % 4096 == 0,
    /// limit % 4096 == 0, 1048576 % limit == 0 — never straddling a MiB boundary).
    async fn download_range(
        &self,
        doc: &DocumentRef,
        offset: u64,
        length: u32,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<bytes::Bytes, TelegramError>;
    /// Refresh a perishable file reference via channels.getMessages-class calls.
    async fn refresh_file_reference(
        &self,
        doc: &DocumentRef,
        cancel: tokio_util::sync::CancellationToken,
        deadline: Option<std::time::Instant>,
    ) -> Result<DocumentRef, TelegramError>;
    /// Enumerate metadata-channel document payloads after `after_message_id`
    /// (SRD §12.7 sync cursor). Returns `(message_id, full document bytes)` in
    /// ascending message_id order, at most `limit` items per call (≤ 100 on
    /// the live transport, matching channels.getMessages batch rules). Each
    /// document is fully fetched through the normal download path, so the
    /// bytes are exactly what was uploaded.
    /// Post a SMALL named document (directory records §8.6: mvd-*.json ≤ 512 KiB).
    /// Unlike upload_document the document keeps its caller-supplied filename.
    async fn send_document_named(
        &self,
        channel: &ChannelRef,
        name: &str,
        bytes: Vec<u8>,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<UploadedDocument, TelegramError>;
    async fn list_metadata_messages(
        &self,
        channel: &ChannelRef,
        after_message_id: i64,
        limit: u32,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Vec<(i64, Vec<u8>)>, TelegramError>;
    /// Review 3.0 §6.3: enumerate the dialogs/channels visible to the logged-in
    /// account (MediaVault destination discovery). Implementations must cache
    /// any learned access hashes internally and MUST NOT expose them.
    async fn list_dialog_channels(&self) -> Result<Vec<DialogChannel>, TelegramError>;
    /// Playback-audit fix (G-1): a manifest embeds the channel access_hash
    /// learned by the PUBLISHING session; a fresh consumer session can get
    /// `CHANNEL_PRIVATE` with that stale hash even for a channel it is a
    /// member of. Implementations re-resolve the channel by id (dialog scan /
    /// cached peer hash) and return the FRESH access hash so the engine can
    /// rebuild the DocumentRef and retry. Mock: no-op (hash never validated).
    async fn re_resolve_channel(
        &self,
        channel_id: i64,
        cancel: tokio_util::sync::CancellationToken,
        deadline: Option<std::time::Instant>,
    ) -> Result<i64, TelegramError>;
}
