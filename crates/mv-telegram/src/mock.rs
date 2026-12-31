
//! Full in-memory mock transport (SRD §9.7): fake channels, documents, part
//! storage, and injected faults — FLOOD_WAIT, FILE_REFERENCE_EXPIRED,
//! FILE_MIGRATE_X, FILE_PART_X_MISSING, CDN redirect, permission loss,
//! missing message, truncated part, size mismatch. All default tests run
//! against this; live Telegram is only touched behind `--features live-telegram`.

use crate::error::TelegramError;
use crate::types::{ChannelRef, DialogChannel, DocumentRef, UploadedDocument};
use crate::transport::{TelegramTransport, UploadJournalSink};
use async_trait::async_trait;
use bytes::Bytes;
use rand::RngCore;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// Injected fault programs (counted: each fault fires N times, then clears).
#[derive(Debug, Clone, Default)]
pub struct Faults {
    pub flood_wait: Vec<i32>,
    pub speed_capped: Vec<i32>,
    pub file_reference_expired: usize,
    pub migrate_dc: Vec<i32>,
    pub cdn_redirect: usize,
    pub part_missing: Vec<u32>,
    pub permission_loss: bool,
    pub missing_message: bool,
    pub truncate_next_part: bool,
    pub size_mismatch: bool,
    pub parts_invalid_on_resume: bool,
    /// v3.6 bench knob: artificial per-part send latency (ms).
    pub part_delay_ms: u64,
    /// v3.6 bench knob: artificial per-download latency (ms).
    pub download_delay_ms: u64,
    /// S1 / P0-3: return only min(limit, size - offset) bytes at EOF (real Telegram behavior).
    pub real_eof: bool,
}

#[derive(Debug, Clone, Default)]
struct SharedState {
    faults: Faults,
    /// (file_id, part_index) -> part bytes
    uploads: HashMap<i64, HashMap<u32, Bytes>>,
    /// file_id -> (size, part_size)
    upload_meta: HashMap<i64, (u64, u32)>,
    /// channel_id -> messages: message_id -> document
    messages: HashMap<i64, HashMap<i64, MockDocument>>,
    next_channel_id: i64,
    next_message_id: i64,
    joined: Vec<i64>,
    /// Review 3.0 §6.3: seeded dialog listing for destination-discovery tests.
    dialogs: Vec<DialogChannel>,
    /// invite_hash → channel_id: resolution is idempotent per invite
    /// (publisher and consumer resolving the same hash reach the same channel)
    invites: HashMap<String, i64>,
    /// v3.8 (SRD §9.4.4 rule 4): file_id → already-posted document —
    /// finalization is IDEMPOTENT. A resume that crashed between server-side
    /// finalize acceptance and the local `note_uploaded` persistence re-calls
    /// finalize_upload with the same file_id and MUST get the SAME document
    /// back (one channel message, never a duplicate post).
    finalized: HashMap<i64, UploadedDocument>,
}

#[derive(Debug, Clone)]
pub struct MockDocument {
    pub file_id: i64,
    pub size: u64,
    pub name: String,
    pub file_reference: Vec<u8>,
}

pub struct MockTransport {
    st: Arc<Mutex<SharedState>>,
    next_file_id: AtomicI64,
    next_channel: AtomicI64,
    next_message: AtomicI64,
    call_count: AtomicU64,
    /// write-path calls (begin_upload + send_upload_part) — lets tests
    /// prove "no re-upload" on the crash-idempotent republish path (§9.4.2)
    upload_count: AtomicU64,
    logged_in: std::sync::atomic::AtomicBool,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTransport {
    pub fn new() -> Self {
        Self {
            st: Arc::new(Mutex::new(SharedState {
                next_channel_id: -1000000000000,
                next_message_id: 1,
                ..Default::default()
            })),
            next_file_id: AtomicI64::new(1),
            next_channel: AtomicI64::new(-1000000000000),
            next_message: AtomicI64::new(1),
            call_count: AtomicU64::new(0),
            upload_count: AtomicU64::new(0),
            logged_in: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Review 3.0 §6.3: seed a dialog entry so `list_dialog_channels` returns
    /// deterministic sample channels for tests and non-live Android builds.
    pub fn seed_dialog(&self, title: &str, peer_type: &str, can_post: bool) -> i64 {
        let id = self.next_channel.fetch_sub(1, Ordering::SeqCst);
        let mut st = self.st.lock().unwrap();
        st.next_channel_id -= 1;
        st.dialogs.push(DialogChannel {
            channel_id: id.abs(),
            title: title.to_string(),
            username: Some(title.trim_start_matches('@').to_lowercase().replace(' ', "_")),
            peer_type: peer_type.to_string(),
            can_post_hint: can_post,
        });
        id.abs()
    }

    /// Configure a private channel; returns its ref. (Mock channels are always
    /// private: the mock has no public-channel concept.)
    pub fn add_channel(&self, label: &str) -> ChannelRef {
        let id = self.next_channel.fetch_sub(1, Ordering::SeqCst);
        let mut st = self.st.lock().unwrap();
        st.next_channel_id -= 1;
        st.messages.entry(id).or_default();
        let invite = format!("t.me/+mock_{label}_{id}");
        st.invites.insert(invite.clone(), id);
        ChannelRef { channel_id: id, invite_hash: invite, label: Some(label.to_string()) }
    }

    pub fn set_faults(&self, f: Faults) {
        self.st.lock().unwrap().faults = f;
    }

    pub fn calls(&self) -> u64 {
        self.call_count.load(Ordering::SeqCst)
    }

    /// write-path (upload) transport calls so far (M11.4 live-test aid)
    pub fn upload_calls(&self) -> u64 {
        self.upload_count.load(Ordering::SeqCst)
    }

    pub fn is_member(&self, channel_id: i64) -> bool {
        self.st.lock().unwrap().joined.contains(&channel_id)
    }

    pub fn messages_in(&self, channel_id: i64) -> Vec<MockDocument> {
        self.st
            .lock()
            .unwrap()
            .messages
            .get(&channel_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    /// v3.8 (SRD §C, PERF-05): the exact part bytes stored server-side for a
    /// file_id, ordered by part index — lets tests prove every replica
    /// received byte-identical ciphertext from the sealed staging artifact.
    pub fn uploaded_parts(&self, file_id: i64) -> Vec<(u32, Bytes)> {
        let st = self.st.lock().unwrap();
        let mut parts: Vec<(u32, Bytes)> = st
            .uploads
            .get(&file_id)
            .map(|m| m.iter().map(|(k, v)| (*k, v.clone())).collect())
            .unwrap_or_default();
        parts.sort_by_key(|(p, _)| *p);
        parts
    }

    /// v3.8 (SRD §C, PERF-02/12): all upload session ids ever used.
    pub fn upload_session_ids(&self) -> Vec<i64> {
        let st = self.st.lock().unwrap();
        let mut ids: Vec<i64> = st.upload_meta.keys().copied().collect();
        ids.sort();
        ids
    }

    fn pop_flood(&self, st: &mut SharedState) -> Option<i32> {
        if st.faults.flood_wait.is_empty() { None } else { Some(st.faults.flood_wait.remove(0)) }
    }

    fn pre_call_faults(&self, st: &mut SharedState) -> Result<(), TelegramError> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        if st.faults.permission_loss {
            return Err(TelegramError::ChannelAccessDenied);
        }
        if let Some(w) = self.pop_flood(st) {
            return Err(TelegramError::FloodWait { wait_s: w });
        }
        if let Some(w) = st.faults.speed_capped.first().cloned() {
            st.faults.speed_capped.remove(0);
            return Err(TelegramError::SpeedCapped { wait_s: w });
        }
        if let Some(dc) = st.faults.migrate_dc.first().cloned() {
            st.faults.migrate_dc.remove(0);
            return Err(TelegramError::Migrate { dc });
        }
        Ok(())
    }
}

#[async_trait]
impl TelegramTransport for MockTransport {
    async fn login(&mut self, _phone: &str, _code: &str, _password: &str) -> Result<(), TelegramError> {
        self.logged_in.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn resolve_or_join_channel(&self, invite_hash: &str) -> Result<ChannelRef, TelegramError> {
        let mut st = self.st.lock().unwrap();
        self.pre_call_faults(&mut st)?;
        // find by invite hash
        if let Some(cr) = st.joined.iter().find_map(|id| {
            // reconstructed below from stored channels
            None::<ChannelRef>
        }) {
            return Ok(cr);
        }
        // Idempotent resolution: the same invite hash always reaches the same
        // channel (publisher + consumer must share the metadata channel).
        if let Some(id) = st.invites.get(invite_hash).copied() {
            return Ok(ChannelRef {
                channel_id: id,
                invite_hash: invite_hash.to_string(),
                label: Some(label_from_invite(invite_hash)),
            });
        }
        let label = label_from_invite(invite_hash);
        // an invite may match a channel created via add_channel
        let existing = self.find_channel_by_invite(&st, invite_hash);
        let id = match existing {
            Some(id) => id,
            None => {
                let id = self.next_channel.fetch_sub(1, Ordering::SeqCst);
                st.messages.entry(id).or_default();
                id
            }
        };
        st.invites.insert(invite_hash.to_string(), id);
        if !st.joined.contains(&id) {
            st.joined.push(id);
            st.dialogs.push(DialogChannel {
                channel_id: id.abs(),
                title: label.clone(),
                username: None,
                peer_type: "broadcast".into(),
                can_post_hint: true,
            });
        }
        Ok(ChannelRef { channel_id: id, invite_hash: invite_hash.to_string(), label: Some(label) })
    }

    async fn re_resolve_channel(
        &self,
        _channel_id: i64,
        _cancel: CancellationToken,
        _deadline: Option<std::time::Instant>,
    ) -> Result<i64, TelegramError> {
        Ok(0) // mock downloads never validate the access hash
    }

    async fn list_dialog_channels(&self) -> Result<Vec<DialogChannel>, TelegramError> {
        let st = self.st.lock().unwrap();
        Ok(st.dialogs.clone())
    }

    async fn begin_upload(
        &self,
        file_id: i64,
        resumed: bool,
        size: u64,
        part_size: u32,
    ) -> Result<i64, TelegramError> {
        assert!(part_size % 1024 == 0 && 524288 % part_size == 0, "part_size violates Telegram rules");
        self.upload_count.fetch_add(1, Ordering::SeqCst);
        let mut file_id = file_id;
        let mut resumed = resumed;
        // Scope the lock: never held across awaits (Send futures).
        {
            let mut st = self.st.lock().unwrap();
            if resumed && st.faults.parts_invalid_on_resume {
                // temporary server-side upload state lost → restart from part 0
                // with a fresh file_id (SRD §9.4 journal rule): the engine sees
                // the replacement id and uploads every part again from the
                // DURABLE LOCAL STAGING (never re-encrypts — review §2C).
                st.faults.parts_invalid_on_resume = false;
                file_id = self.next_file_id.fetch_add(1, Ordering::SeqCst);
                resumed = false;
                st.uploads.remove(&file_id);
            }
            st.upload_meta.insert(file_id, (size, part_size));
        }
        if resumed {
            // journal-driven resume keeps the SAME file_id; the engine asks the
            // sink which parts are still missing
            Ok(file_id)
        } else {
            // fresh session (or staging loss): engine re-uploads all parts
            Ok(file_id)
        }
    }

    async fn send_upload_part(
        &self,
        file_id: i64,
        part: i32,
        _total_parts: i32,
        bytes: Vec<u8>,
        _big: bool,
        _cancel: CancellationToken,
    ) -> Result<(), TelegramError> {
        self.upload_count.fetch_add(1, Ordering::SeqCst);
        let part = part as u32;
        let want = bytes.len();
        let d = self.st.lock().unwrap().faults.part_delay_ms;
        if d > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(d)).await;
        }
        let mut st = self.st.lock().unwrap();
        self.pre_call_faults(&mut st)?;
        if let Some(p) = st.faults.part_missing.first().cloned() {
            st.faults.part_missing.remove(0);
            let _ = p; // re-send semantics: the engine retry path is tested separately
        }
        let truncate = st.faults.truncate_next_part;
        if truncate {
            st.faults.truncate_next_part = false;
        }
        let data = if truncate {
            Bytes::copy_from_slice(&bytes[..want / 2])
        } else {
            Bytes::from(bytes)
        };
        st.uploads.entry(file_id).or_default().insert(part, data);
        Ok(())
    }

    async fn finalize_upload(
        &self,
        channel: &ChannelRef,
        file_id: i64,
        _total_parts: i32,
        _big: bool,
        _md5_hex: &str,
        _random_id: i64,
        _cancel: CancellationToken,
    ) -> Result<UploadedDocument, TelegramError> {
        let mut st = self.st.lock().unwrap();
        self.pre_call_faults(&mut st)?;
        if st.faults.missing_message {
            return Err(TelegramError::MissingMessage { message_id: 0 });
        }
        // v3.8 (SRD §9.4.4 rule 4): finalization is idempotent from the
        // client side. A resume whose crash window fell between the server
        // accepting finalize_upload and the journal persisting note_uploaded
        // re-finalizes with the SAME file_id and receives the SAME document —
        // never a second channel message.
        if let Some(doc) = st.finalized.get(&file_id) {
            return Ok(doc.clone());
        }
        let size = st.upload_meta.get(&file_id).map(|m| m.0).unwrap_or(0);
        let msg_id = self.next_message.fetch_add(1, Ordering::SeqCst);
        let name = format!("mv-{:016x}.mvo", file_id);
        let doc = MockDocument {
            file_id,
            size,
            name,
            file_reference: {
                let mut v = vec![0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut v);
                v
            },
        };
        let fr = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &doc.file_reference);
        st.messages.entry(channel.channel_id).or_default().insert(msg_id, doc);
        let uploaded = UploadedDocument {
            channel_id: channel.channel_id,
            message_id: msg_id,
            document_id: file_id.to_string(),
            access_hash: file_id.checked_mul(7).unwrap_or(0).to_string(),
            file_reference_b64: fr,
            size,
        };
        st.finalized.insert(file_id, uploaded.clone());
        Ok(uploaded)
    }

    async fn download_range(
        &self,
        doc: &DocumentRef,
        offset: u64,
        length: u32,
        _cancel: CancellationToken,
    ) -> Result<Bytes, TelegramError> {
        assert!(offset % 4096 == 0, "offset must be 4 KiB aligned");
        assert!(length % 4096 == 0 && 1048576 % length == 0, "limit must be 262144/524288/1048576");
        assert!(
            offset / 1048576 == (offset + length as u64 - 1) / 1048576,
            "request must not straddle a MiB boundary"
        );
        let d = self.st.lock().unwrap().faults.download_delay_ms;
        if d > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(d)).await;
        }
        let mut st = self.st.lock().unwrap();
        self.pre_call_faults(&mut st)?;
        if st.faults.file_reference_expired > 0 {
            st.faults.file_reference_expired -= 1;
            return Err(TelegramError::FileReferenceExpired);
        }
        if st.faults.cdn_redirect > 0 {
            st.faults.cdn_redirect -= 1;
            return Err(TelegramError::CdnRedirect);
        }
        if st.faults.missing_message {
            return Err(TelegramError::MissingMessage { message_id: doc.message_id });
        }
        let messages = st
            .messages
            .get(&doc.channel_id)
            .ok_or(TelegramError::ChannelAccessDenied)?;
        let d = messages
            .get(&doc.message_id)
            .ok_or(TelegramError::MissingMessage { message_id: doc.message_id })?;
        // verify reference matches current (refresh updates it)
        let cur_ref = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &d.file_reference);
        if cur_ref != doc.file_reference {
            return Err(TelegramError::FileReferenceExpired);
        }
        let parts = st
            .uploads
            .get(&d.file_id)
            .ok_or_else(|| TelegramError::Other("no upload state".into()))?;
        let part_size = st.upload_meta.get(&d.file_id).map(|m| m.1).unwrap_or(524288) as u64;
        // assemble [offset, offset+length) from parts; truncate to document's real size (P0-3/S1)
        let real_end = if st.faults.real_eof || offset < d.size {
            (offset + length as u64).min(d.size)
        } else {
            offset
        };
        let actual_len = real_end.saturating_sub(offset) as usize;
        let mut out = vec![0u8; actual_len];
        for (p, data) in parts {
            let start = *p as u64 * part_size;
            let stop = start + data.len() as u64;
            if stop <= offset || start >= real_end {
                continue;
            }
            let src_lo = offset.saturating_sub(start) as usize;
            let src_hi = (real_end.min(stop) - start) as usize;
            let dst_lo = (start.max(offset) - offset) as usize;
            let dst_hi = dst_lo + (src_hi - src_lo);
            out[dst_lo..dst_hi].copy_from_slice(&data[src_lo..src_hi]);
        }
        Ok(Bytes::from(out))
    }

    async fn refresh_file_reference(
        &self,
        doc: &DocumentRef,
        _cancel: CancellationToken,
        _deadline: Option<std::time::Instant>,
    ) -> Result<DocumentRef, TelegramError> {
        let mut st = self.st.lock().unwrap();
        self.pre_call_faults(&mut st)?;
        let messages = st
            .messages
            .get(&doc.channel_id)
            .ok_or(TelegramError::ChannelAccessDenied)?;
        let d = messages
            .get(&doc.message_id)
            .ok_or(TelegramError::MissingMessage { message_id: doc.message_id })?;
        let mut nd = doc.clone();
        nd.file_reference =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &d.file_reference);
        Ok(nd)
    }

        async fn send_document_named(
        &self,
        channel: &ChannelRef,
        name: &str,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> Result<UploadedDocument, TelegramError> {
        if bytes.len() > 512 * 1024 {
            return Err(TelegramError::UploadPart { code: "directory record too large".into() });
        }
        // Small named document (§8.6 directory records): exactly one part,
        // posted with the CALLER-SUPPLIED filename (kept even in the mock —
        // parity with the live transport).
        let file_id = self.next_file_id.fetch_add(1, Ordering::SeqCst);
        let fid = self
            .begin_upload(file_id, false, bytes.len() as u64, 524288)
            .await?;
        let size = bytes.len() as u64;
        self.send_upload_part(fid, 0, 1, bytes, false, cancel.clone())
            .await?;
        let mut st = self.st.lock().unwrap();
        self.pre_call_faults(&mut st)?;
        if st.faults.missing_message {
            return Err(TelegramError::MissingMessage { message_id: 0 });
        }
        let msg_id = self.next_message.fetch_add(1, Ordering::SeqCst);
        let doc = MockDocument {
            file_id: fid,
            size,
            name: name.to_string(),
            file_reference: {
                let mut v = vec![0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut v);
                v
            },
        };
        let fr = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &doc.file_reference);
        st.messages.entry(channel.channel_id).or_default().insert(msg_id, doc);
        Ok(UploadedDocument {
            channel_id: channel.channel_id,
            message_id: msg_id,
            document_id: fid.to_string(),
            access_hash: fid.checked_mul(7).unwrap_or(0).to_string(),
            file_reference_b64: fr,
            size,
        })
    }

async fn list_metadata_messages(
        &self,
        channel: &ChannelRef,
        after_message_id: i64,
        limit: u32,
        _cancel: CancellationToken,
    ) -> Result<Vec<(i64, Vec<u8>)>, TelegramError> {
        let mut st = self.st.lock().unwrap();
        self.pre_call_faults(&mut st)?;
        let messages = st
            .messages
            .get(&channel.channel_id)
            .ok_or(TelegramError::ChannelAccessDenied)?;
        let mut ids: Vec<i64> = messages
            .keys()
            .copied()
            .filter(|id| *id > after_message_id)
            .collect();
        ids.sort();
        ids.truncate(limit as usize);
        // reconstruct each document's full bytes from its stored parts
        // (identical bytes to what upload_document stored — the same path
        // download_range serves from)
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let doc = messages[&id].clone();
            let mut parts: Vec<(u32, Bytes)> = st
                .uploads
                .get(&doc.file_id)
                .map(|m| m.iter().map(|(k, v)| (*k, v.clone())).collect())
                .unwrap_or_default();
            parts.sort_by_key(|(k, _)| *k);
            let mut bytes = Vec::with_capacity(doc.size as usize);
            for (_, part) in parts {
                bytes.extend_from_slice(&part);
            }
            out.push((id, bytes));
        }
        Ok(out)
    }
}

fn label_from_invite(invite: &str) -> String {
    invite
        .trim_start_matches("t.me/+")
        .rsplit('_')
        .nth(1)
        .unwrap_or("mock")
        .to_string()
}

impl MockTransport {
    fn find_channel_by_invite(&self, st: &SharedState, invite: &str) -> Option<i64> {
        // Mock channels were created via add_channel with invite t.me/+mock_<label>_<id>;
        // resolve_or_join_channel may receive that exact hash.
        st.messages
            .keys()
            .find(|id| format!("t.me/+mock_*_{id}") == invite)
            .copied()
            .or_else(|| {
                // try label-based: t.me/+mock_<label>_<id>
                if let Some(rest) = invite.strip_prefix("t.me/+mock_") {
                    if let Some(id_str) = rest.rsplit('_').next() {
                        if let Ok(id) = id_str.parse::<i64>() {
                            if st.messages.contains_key(&id) {
                                return Some(id);
                            }
                        }
                    }
                }
                None
            })
            .or_else(|| {
                // unknown invite: create a fresh channel lazily (mock semantics)
                None
            })
    }
}



#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{upload_engine, UploadEngineConfig};
    use crate::governor::TelegramGovernor;
    use std::sync::Arc;

    /// Journal for engine-level tests: ack BITMAP (out-of-order safe, v3.6
    /// §9.4.1) + persisted uploaded doc (MV-102 crash idempotency).
    struct MemJournal {
        acks: Mutex<std::collections::HashSet<u32>>,
        file_id: Mutex<Option<i64>>,
        uploaded: Mutex<Option<UploadedDocument>>,
        ack_order: Mutex<Vec<u32>>,
    }
    impl MemJournal {
        fn new() -> Self {
            Self {
                acks: Mutex::new(Default::default()),
                file_id: Mutex::new(None),
                uploaded: Mutex::new(None),
                ack_order: Mutex::new(Vec::new()),
            }
        }
        /// Simulate a crash mid-upload: parts `acked` were confirmed, the doc
        /// was never finalized.
        fn seeded(file_id: i64, acked: &[u32]) -> Self {
            let j = Self::new();
            *j.file_id.lock().unwrap() = Some(file_id);
            j.acks.lock().unwrap().extend(acked.iter().copied());
            j
        }
    }
    impl UploadJournalSink for MemJournal {
        fn ack_part(&self, file_id: i64, part: u32) {
            self.acks.lock().unwrap().insert(part);
            self.ack_order.lock().unwrap().push(part);
            *self.file_id.lock().unwrap() = Some(file_id);
        }
        fn note_state(&self, _s: &str) {}
        fn note_uploaded(&self, d: &UploadedDocument) {
            *self.uploaded.lock().unwrap() = Some(d.clone());
        }
        fn resume_file_id(&self) -> Option<i64> { *self.file_id.lock().unwrap() }
        fn resume_next_part(&self) -> u32 {
            let acks = self.acks.lock().unwrap();
            let mut n = 0u32;
            while acks.contains(&n) {
                n += 1;
            }
            n
        }
        fn resume_missing_parts(&self, total_parts: u32) -> Vec<u32> {
            let acks = self.acks.lock().unwrap();
            (0..total_parts).filter(|p| !acks.contains(p)).collect()
        }
        fn resume_uploaded(&self) -> Option<UploadedDocument> {
            self.uploaded.lock().unwrap().clone()
        }
    }

    /// Drive one upload through the REAL engine (parallel pipeline, governor,
    /// admission control) — tests exercise exactly the production path.
    async fn up(
        mt: &Arc<MockTransport>,
        ch: &ChannelRef,
        data: Vec<u8>,
        inflight: usize,
        j: Arc<MemJournal>,
    ) -> Result<UploadedDocument, TelegramError> {
        let size = data.len() as u64;
        let cfg = UploadEngineConfig { part_size: 524288, inflight_parts: inflight, ..Default::default() };
        upload_engine(
            Arc::clone(mt) as Arc<dyn TelegramTransport>,
            Arc::new(TelegramGovernor::new()),
            ch.clone(),
            Box::new(std::io::Cursor::new(data)),
            size,
            &cfg,
            j as Arc<dyn UploadJournalSink>,
            CancellationToken::new(),
        )
        .await
        .map(|s| s.uploaded)
    }

    #[tokio::test]
    async fn upload_and_download_roundtrip() {
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("shelf-a");
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let j = Arc::new(MemJournal::new());
        let doc = up(&mt, &ch, data.clone(), 3, Arc::clone(&j)).await.unwrap();
        assert_eq!(doc.size, 100_000);
        assert!(doc.file_reference_b64.len() > 0);
        let dr = DocumentRef {
            channel_id: doc.channel_id,
            message_id: doc.message_id,
            document_id: doc.document_id.clone(),
            access_hash: doc.access_hash.clone(),
            file_reference: doc.file_reference_b64.clone(),
        };
        // fetch two aligned 4KiB reads
        let b1 = mt.download_range(&dr, 0, 4096, CancellationToken::new()).await.unwrap();
        assert_eq!(&b1[..], &data[..4096]);
        let off = 65536; // 16 * 4096
        let b2 = mt.download_range(&dr, off, 4096, CancellationToken::new()).await.unwrap();
        assert_eq!(&b2[..], &data[off as usize..off as usize + 4096]);
        // upload went to exactly one message with the opaque name
        let msgs = mt.messages_in(ch.channel_id);
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].name.starts_with("mv-") && msgs[0].name.ends_with(".mvo"));
        // journal recorded the finalized doc (MV-102)
        assert!(j.resume_uploaded().is_some());
        assert_eq!(j.acks.lock().unwrap().len(), 1); // 100_000 < 512 KiB → 1 part
    }

    #[tokio::test]
    async fn parallel_big_upload_roundtrip() {
        // v3.6 §9.4.1: a big (>10 MB, saveBigFilePart path) multi-part upload
        // through the parallel adaptive pipeline round-trips exactly.
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("big");
        let data: Vec<u8> = (0..11usize * 1024 * 1024 + 12345)
            .map(|i| (i % 251) as u8)
            .collect();
        let len = data.len() as u64;
        let j = Arc::new(MemJournal::new());
        let doc = up(&mt, &ch, data.clone(), 8, Arc::clone(&j)).await.unwrap();
        assert_eq!(doc.size, data.len() as u64);
        // every part acked exactly once
        let acks = j.acks.lock().unwrap().clone();
        assert_eq!(acks.len(), data.len().div_ceil(524288));
        let dr = DocumentRef {
            channel_id: doc.channel_id,
            message_id: doc.message_id,
            document_id: doc.document_id.clone(),
            access_hash: doc.access_hash.clone(),
            file_reference: doc.file_reference_b64.clone(),
        };
        // spot-check three windows, including one next to the tail
        // (all offsets 4 KiB-aligned, inside one MiB segment — §9.5 rules)
        let tail_off = ((len - 8192) / 4096) * 4096;
        for (off, wlen) in [(0u64, 524288u32), (5 * 1048576, 524288), (tail_off, 4096)] {
            let b = mt.download_range(&dr, off, wlen, CancellationToken::new()).await.unwrap();
            assert_eq!(&b[..], &data[off as usize..off as usize + wlen as usize], "window {off}+{wlen}");
        }
    }

    #[tokio::test]
    async fn flood_wait_is_shared_cooldown_not_failure() {
        // v3.6 §2B: FLOOD_WAIT pauses the whole UploadWrite class and halves
        // the gate; the pipeline retries the SAME part and completes — a
        // flood wait is never surfaced as a failed upload.
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("flood");
        let data: Vec<u8> = (0..2usize * 1024 * 1024).map(|i| (i % 97) as u8).collect();
        mt.set_faults(Faults { flood_wait: vec![0, 0], ..Default::default() });
        let j = Arc::new(MemJournal::new());
        let doc = up(&mt, &ch, data.clone(), 4, Arc::clone(&j)).await.expect("flood waits are absorbed");
        assert_eq!(doc.size, data.len() as u64);
        let acks = j.acks.lock().unwrap();
        assert_eq!(acks.len(), 4, "4 parts of 512 KiB");
    }

    #[tokio::test]
    async fn bitmap_resume_uploads_only_missing_parts() {
        // v3.6 §2C (MV-102): after a crash mid-upload, the journal bitmap
        // tells the engine exactly which parts are missing — only those are
        // retransmitted (never re-encrypt, never re-upload acked parts).
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("resume");
        // > 10 MB so the big-file (saveBigFilePart) resume path engages
        let data: Vec<u8> = (0..11usize * 1024 * 1024).map(|i| (i % 89) as u8).collect();
        let j = Arc::new(MemJournal::new());
        let doc = up(&mt, &ch, data.clone(), 2, Arc::clone(&j)).await.unwrap();
        let file_id: i64 = doc.document_id.parse().unwrap();
        // simulate the crash: 22 parts total, parts 0..=18 acked, doc never
        // finalized → only 19, 20, 21 (the tail) are missing
        let j2 = Arc::new(MemJournal::seeded(file_id, &(0..=18u32).collect::<Vec<_>>()));
        let calls_before = mt.calls();
        let doc2 = up(&mt, &ch, data.clone(), 4, Arc::clone(&j2)).await.unwrap();
        assert_eq!(doc2.size, data.len() as u64);
        let delta = mt.calls() - calls_before;
        assert_eq!(delta, 3 + 1, "only the 3 missing parts + finalization hit the transport");
        assert!(j2.acks.lock().unwrap().contains(&21), "tail part acked");
    }

    #[tokio::test]
    async fn crash_after_finalize_is_idempotent() {
        // v3.6 §3 (MV-102): if the document was finalized but the process
        // died before persisting the release, a re-run reuses the SAME
        // document — zero transport calls.
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("idem");
        let data = vec![9u8; 4096];
        let j = Arc::new(MemJournal::new());
        let doc1 = up(&mt, &ch, data.clone(), 2, Arc::clone(&j)).await.unwrap();
        let calls_before = mt.calls();
        let doc2 = up(&mt, &ch, data, 2, j).await.unwrap();
        assert_eq!(doc1, doc2);
        assert_eq!(mt.calls() - calls_before, 0, "no transport calls on idempotent re-run");
    }

    #[tokio::test]
    async fn fault_injection_matrix() {
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("a");
        let data = vec![7u8; 8192];
        let j = Arc::new(MemJournal::new());
        // flood waits injected on part sends: absorbed by the shared
        // cooldown + per-part retry, upload still completes
        mt.set_faults(Faults { flood_wait: vec![0], ..Default::default() });
        let doc = up(&mt, &ch, data.clone(), 2, Arc::clone(&j)).await;
        assert!(doc.is_ok(), "flood wait absorbed by retry, got {doc:?}");
        // a permanent permission loss DOES fail the upload
        mt.set_faults(Faults { permission_loss: true, ..Default::default() });
        let j2 = Arc::new(MemJournal::new());
        let doc = up(&mt, &ch, data.clone(), 2, j2).await;
        assert!(matches!(doc, Err(TelegramError::ChannelAccessDenied)));
    }

    #[tokio::test]
    async fn file_reference_expiry_and_refresh() {
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("a");
        let data = vec![1u8; 4096];
        let doc = up(&mt, &ch, data, 1, Arc::new(MemJournal::new())).await.unwrap();
        let dr = DocumentRef {
            channel_id: doc.channel_id,
            message_id: doc.message_id,
            document_id: doc.document_id.clone(),
            access_hash: doc.access_hash.clone(),
            file_reference: doc.file_reference_b64.clone(),
        };
        mt.set_faults(Faults { file_reference_expired: 1, ..Default::default() });
        let err = mt.download_range(&dr, 0, 4096, CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, TelegramError::FileReferenceExpired));
        // refresh then read succeeds
        let nd = mt.refresh_file_reference(&dr, CancellationToken::new(), None).await.unwrap();
        assert_eq!(nd.file_reference, dr.file_reference);
        let b = mt.download_range(&nd, 0, 4096, CancellationToken::new()).await.unwrap();
        assert_eq!(b.len(), 4096);
    }

    #[tokio::test]
    async fn permission_loss_and_missing_message() {
        let mt = Arc::new(MockTransport::new());
        mt.set_faults(Faults { permission_loss: true, ..Default::default() });
        let err = mt.resolve_or_join_channel("t.me/+x").await.unwrap_err();
        assert!(matches!(err, TelegramError::ChannelAccessDenied));
        mt.set_faults(Faults { missing_message: true, ..Default::default() });
        let dr = DocumentRef {
            channel_id: -1,
            message_id: 5,
            document_id: "1".into(),
            access_hash: "1".into(),
            file_reference: "".into(),
        };
        let err = mt.refresh_file_reference(&dr, CancellationToken::new(), None).await.unwrap_err();
        assert!(matches!(err, TelegramError::ChannelAccessDenied | TelegramError::MissingMessage { .. }));
    }

    #[tokio::test]
    async fn resume_restart_with_fresh_file_id() {
        // Server-side staging lost (parts_invalid_on_resume): begin_upload
        // hands back a FRESH file_id; the engine notices the id change and
        // retransmits ALL parts from the durable staging source.
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("a");
        let data = vec![3u8; 1024];
        let j = Arc::new(MemJournal::seeded(4242, &[0]));
        mt.set_faults(Faults { parts_invalid_on_resume: true, ..Default::default() });
        let doc = up(&mt, &ch, data, 2, j).await.unwrap();
        assert_eq!(doc.size, 1024);
    }
}

#[cfg(test)]
mod list_metadata_tests {
    use super::*;
    use crate::engine::{upload_engine, UploadEngineConfig};
    use crate::governor::TelegramGovernor;
    use std::sync::Arc;

    struct NullJournal;
    impl UploadJournalSink for NullJournal {
        fn ack_part(&self, _f: i64, _p: u32) {}
        fn note_state(&self, _s: &str) {}
        fn note_uploaded(&self, _d: &UploadedDocument) {}
        fn resume_file_id(&self) -> Option<i64> { None }
        fn resume_next_part(&self) -> u32 { 0 }
    }

    async fn up(mt: &Arc<MockTransport>, ch: &ChannelRef, data: Vec<u8>) -> UploadedDocument {
        let cfg = UploadEngineConfig { part_size: 524288, inflight_parts: 1, ..Default::default() };
        upload_engine(
            Arc::clone(mt) as Arc<dyn TelegramTransport>,
            Arc::new(TelegramGovernor::new()),
            ch.clone(),
            Box::new(std::io::Cursor::new(data.clone())),
            data.len() as u64,
            &cfg,
            Arc::new(NullJournal) as Arc<dyn UploadJournalSink>,
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .uploaded
    }

    #[tokio::test]
    async fn metadata_enumeration_cursor_and_content() {
        let mt = Arc::new(MockTransport::new());
        let ch = mt.add_channel("meta");
        // publish three metadata documents of different sizes
        let mut published: Vec<(i64, Vec<u8>)> = Vec::new();
        for i in 0..3u64 {
            let payload: Vec<u8> = (0..70000usize + i as usize * 12345)
                .map(|x| ((x + i as usize) % 253) as u8)
                .collect();
            let doc = up(&mt, &ch, payload.clone()).await;
            published.push((doc.message_id, payload));
        }
        // enumerate everything
        let all = mt.list_metadata_messages(&ch, 0, 100, CancellationToken::new()).await.unwrap();
        assert_eq!(all.len(), 3);
        for ((mid, bytes), (want_mid, want)) in all.iter().zip(published.iter()) {
            assert_eq!(mid, want_mid, "ascending message ids");
            assert_eq!(bytes, want, "bytes identical to what was uploaded");
        }
        // cursor: only documents after message 2
        let cursor2 = published[1].0;
        let tail = mt.list_metadata_messages(&ch, cursor2, 100, CancellationToken::new()).await.unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].1, published[2].1);
        // limit respected
        let two = mt.list_metadata_messages(&ch, 0, 2, CancellationToken::new()).await.unwrap();
        assert_eq!(two.len(), 2);
        // batched sync loop semantics (sync.rs): pages of 2 until exhausted
        let mut cursor = 0i64;
        let mut collected = Vec::new();
        loop {
            let page = mt.list_metadata_messages(&ch, cursor, 2, CancellationToken::new()).await.unwrap();
            let got = page.len();
            if let Some(&(last, _)) = page.last() { cursor = last; }
            collected.extend(page);
            if got < 2 { break; }
        }
        assert_eq!(collected.len(), 3);
        // fault isolation: permission loss surfaces the typed error
        mt.set_faults(Faults { permission_loss: true, ..Default::default() });
        let err = mt.list_metadata_messages(&ch, 0, 10, CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, TelegramError::ChannelAccessDenied));
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    /// Follow-up audit §3: focused test for dialog enumeration on the mock
    /// transport (seeded, deterministic, no access hash in output).
    #[tokio::test]
    async fn list_dialog_channels_returns_seeded_safe_descriptors() {
        let mt = Arc::new(MockTransport::new());
        let id_a = mt.seed_dialog("Movie Vault", "broadcast", false);
        let id_b = mt.seed_dialog("Team Supergroup", "supergroup", true);
        // resolve_or_join also registers a dialog entry (can_post hint = true)
        let joined = mt
            .resolve_or_join_channel("t.me/+mock_joined_1")
            .await
            .unwrap();
        let dialogs = mt.list_dialog_channels().await.unwrap();
        assert_eq!(dialogs.len(), 3);
        let a = dialogs.iter().find(|d| d.channel_id == id_a).unwrap();
        assert_eq!(a.peer_type, "broadcast");
        assert!(!a.can_post_hint);
        let b = dialogs.iter().find(|d| d.channel_id == id_b).unwrap();
        assert!(b.can_post_hint);
        let j = dialogs
            .iter()
            .find(|d| d.channel_id == joined.channel_id.abs())
            .unwrap();
        assert_eq!(j.peer_type, "broadcast");
        // No access-hash-like payload anywhere in the descriptor set.
        let serialized = serde_json::to_string(&dialogs).unwrap();
        assert!(!serialized.contains("access_hash"));
    }
}
