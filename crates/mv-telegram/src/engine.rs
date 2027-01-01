
//! Upload/download engines (SRD §9.4, §9.5; v3.6 §9.4.1 parallel adaptive
//! multipart transfer) and alignment helpers.

use crate::error::TelegramError;
use crate::governor::{GovernorKey, MethodClass, TelegramGovernor};
use crate::transport::{TelegramTransport, UploadJournalSink};
use crate::types::{DocumentRef, UploadedDocument};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Legal `upload.getFile` limits (SRD §9.5): limit % 4096 == 0 and
/// 1048576 % limit == 0.
// NOTE: 1048576 is deliberately NOT legal here: a GetFile reply with a
// 1 MB blob exceeds grammers' MTProto Message::MAX_BODY_SIZE
// (MAX_TRANSPORT_BUFFER_SIZE = 0xff000 minus framing) and panics the
// deserializer (manual_tl.rs:91). Cap at 512 KB, grammers' own
// downloader MAX_CHUNK_SIZE.
const LEGAL_LIMITS: [u32; 2] = [262144, 524288];

/// Split a desired byte range [start, end) into legal `upload.getFile`
/// requests: offset % 4096 == 0, limit ∈ LEGAL_LIMITS, never straddling a
/// 1 MiB boundary (SRD §9.5). Returns (offset, limit, bytes_to_copy_from_response).
/// The first request's offset is rounded DOWN to a 4096 boundary (caller trims
/// the prefix); every request stays inside one MiB segment (small tails are
/// covered by anchoring the request to the segment's end).
pub fn download_aligned_ranges(start: u64, end: u64) -> Vec<(u64, u32)> {
    let mut out = Vec::new();
    if end <= start {
        return out;
    }
    let mut pos = start / 4096 * 4096; // align down; prefix trimmed by caller
    while pos < end {
        let mib_index = pos / 1048576;
        let mib_end = (mib_index + 1) * 1048576;
        let seg_stop = end.min(mib_end);
        if seg_stop <= pos {
            break;
        }
        // largest legal limit that fits between pos and the MiB boundary
        let room = (mib_end - pos) as u32;
        match LEGAL_LIMITS.iter().copied().rev().find(|l| *l <= room) {
            Some(limit) => {
                out.push((pos, limit));
                pos += limit as u64;
            }
            None => {
                // tail smaller than any legal limit: anchor the request to the
                // MiB end so it stays inside this segment (caller trims)
                out.push((mib_end - LEGAL_LIMITS[0] as u64, LEGAL_LIMITS[0]));
                pos = mib_end;
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct UploadEngineConfig {
    pub part_size: u32,     // 524288 default; validated: %1024==0 && 524288%v==0
    pub inflight_parts: usize, // 1..=8
    pub timeout_seconds: u64,  // 120 for upload parts
    pub max_retries: u32,      // default 4
    /// v3.8 (SRD §9.6.2 / §T): per-run retry/amplification accounting. The
    /// engine is the SINGLE retry layer (§9.6.2 rule 1): every part send,
    /// part retry and flood event lands in this shared counter set so the
    /// publisher can log and persist the run summary (flood budget: a run
    /// exceeding FLOOD_EVENT_BUDGET flood events raises an operator warning).
    pub stats: Arc<UploadStats>,
}

impl Default for UploadEngineConfig {
    fn default() -> Self {
        Self {
            part_size: 524288,
            inflight_parts: 3,
            timeout_seconds: 120,
            max_retries: 4,
            stats: Arc::new(UploadStats::default()),
        }
    }
}

/// v3.8 (SRD §9.6.2 / §T): transport-call accounting for one publish run.
/// Cheap atomics — no locks on the upload hot path.
#[derive(Debug, Default)]
pub struct UploadStats {
    pub parts_sent: AtomicU64,
    pub part_retries: AtomicU64,
    pub flood_events: AtomicU64,
    pub bytes_uploaded: AtomicU64,
    /// v3.8 §T: parts sent by a RESUMED session (idempotent re-sends of
    /// remotely-accepted-but-locally-unacked parts — the §9.4.4 bound: at
    /// most one duplicate part per crash).
    pub resumed_parts_sent: AtomicU64,
}

impl UploadStats {
    pub fn snapshot(&self) -> UploadStatsSnapshot {
        UploadStatsSnapshot {
            parts_sent: self.parts_sent.load(Ordering::Relaxed),
            part_retries: self.part_retries.load(Ordering::Relaxed),
            flood_events: self.flood_events.load(Ordering::Relaxed),
            bytes_uploaded: self.bytes_uploaded.load(Ordering::Relaxed),
            resumed_parts_sent: self.resumed_parts_sent.load(Ordering::Relaxed),
        }
    }
}

/// Serializable point-in-time copy (persisted with the release, §T).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UploadStatsSnapshot {
    pub parts_sent: u64,
    pub part_retries: u64,
    pub flood_events: u64,
    pub bytes_uploaded: u64,
    pub resumed_parts_sent: u64,
}

/// v3.8 (SRD §9.6.2 rule 3): the operator-visible flood budget for one run.
pub const FLOOD_EVENT_BUDGET: u64 = 64;

pub struct UploadJobState {
    pub uploaded: UploadedDocument,
}

/// How many successes (in any worker) before the adaptive concurrency grows
/// by one (bounded by `UploadEngineConfig::inflight_parts`).
const ADAPTIVE_GROW_EVERY: usize = 4;

/// Shared state of one parallel upload (v3.6 §9.4.1).
struct UploadShared {
    /// The single source reader, guarded so parts are read strictly in
    /// ascending order (disk-friendly, and the small-file md5 stays ordered).
    source: tokio::sync::Mutex<Box<dyn tokio::io::AsyncRead + Unpin + Send>>,
    reader_pos: AtomicU64,
    /// Ascending part indices still to upload (bitmap from the journal on
    /// resume — holes included, so only missing parts are retransmitted).
    missing: Vec<u32>,
    next_missing: AtomicUsize,
    /// md5 over the full part stream (small files only).
    md5: Mutex<Option<md5::Context>>,
    /// Adaptive in-flight gate: permits == current parallelism.
    gate: tokio::sync::Semaphore,
    limit: AtomicUsize,
    /// P1-3: permits owed when shrink() couldn't forget them immediately.
    permit_debt: AtomicUsize,
    success_streak: AtomicUsize,
    /// Worker-local abort (a permanent part error cancels the whole upload).
    child: CancellationToken,
    /// v3.8 §T: this session was resumed from the journal (its re-sent parts
    /// are idempotent duplicates, §9.4.4).
    is_resume: bool,
}

impl UploadShared {
    fn grow(&self, max: usize) {
        let cur = self.limit.load(Ordering::SeqCst);
        if cur < max {
            self.limit.store(cur + 1, Ordering::SeqCst);
            let debt = self.permit_debt.load(Ordering::SeqCst);
            if debt > 0 {
                let _ = self.permit_debt.compare_exchange(
                    debt,
                    debt - 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            } else {
                self.gate.add_permits(1);
            }
        }
    }
    fn shrink(&self) {
        let cur = self.limit.load(Ordering::SeqCst);
        if cur > 1 {
            let new = (cur / 2).max(1);
            let reduce = cur - new;
            self.limit.store(new, Ordering::SeqCst);
            // Forget what is currently available and record any remaining debt
            // so returning permits are forgotten before waking another worker.
            let avail = self.gate.available_permits();
            let dropped = reduce.min(avail);
            if dropped > 0 {
                self.gate.forget_permits(dropped);
            }
            let remaining = reduce - dropped;
            if remaining > 0 {
                self.permit_debt.fetch_add(remaining, Ordering::SeqCst);
            }
        }
    }
    fn release_gate_permit<'a>(&'a self, permit: tokio::sync::SemaphorePermit<'a>) {
        let debt = self.permit_debt.load(Ordering::SeqCst);
        if debt > 0
            && self
                .permit_debt
                .compare_exchange(debt, debt - 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            permit.forget();
        } else {
            drop(permit);
        }
    }
}

/// Drive one object upload through the shared BOUNDED ADAPTIVE pipeline
/// (SRD §9.4; v3.6 §9.4.1, review §2A/§2B):
///
/// - parts are read from `source` strictly in ascending order (skip-reading
///   across journal-acked parts on resume — never re-encrypt, never re-read
///   from the network);
/// - up to `inflight_parts` sends run in parallel, each holding BOTH the
///   governor's global and per-channel admission permits (§9.6.1);
/// - concurrency is adaptive: +1 every ADAPTIVE_GROW_EVERY successes,
///   halved (min 1) on FLOOD_WAIT/FLOOD_PREMIUM_WAIT — the cooldown itself
///   is a shared class-wide governor state, never a per-worker retry loop;
/// - individual failed parts retry alone (up to `max_retries`); a permanent
///   error aborts the whole upload;
/// - every acked part is journaled immediately (out-of-order safe); the
///   final document coordinates are journaled before returning, so a crash
///   between finalization and catalog persist reuses the document instead
///   of posting a duplicate (review §3, MV-102).
/// - v3.8 (SRD §9.4.4) acknowledgement reconciliation: part states are
///   exactly {acked, in_flight, missing}. An UNCERTAIN outcome (timeout, or
///   a crash before `ack_part` persisted) costs at most ONE idempotent
///   duplicate part — `saveBigFilePart(file_id, part, bytes)` overwrites
///   server state, never a whole object — and completion NEVER advances on a
///   timeout (§9.4.4 rule 2). A resume whose crash window fell between
///   server-side finalize acceptance and the journal's `note_uploaded`
///   re-finalizes with the PERSISTED file_id before any fresh upload session
///   is considered (finalization is idempotent from the client side); only a
///   rejected session (server-side staging lost) restarts from part 0 with a
///   fresh file_id, reading the sealed staging artifact again — never
///   re-encrypting (§9.4.4 rule 5).
pub async fn upload_engine(
    transport: Arc<dyn TelegramTransport>,
    governor: Arc<TelegramGovernor>,
    channel: crate::types::ChannelRef,
    source: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
    size: u64,
    cfg: &UploadEngineConfig,
    journal: Arc<dyn UploadJournalSink>,
    cancel: CancellationToken,
) -> Result<UploadJobState, TelegramError> {
    if !(512..=524288).contains(&cfg.part_size)
        || cfg.part_size % 1024 != 0
        || 524288 % cfg.part_size != 0
    {
        return Err(TelegramError::UploadPart { code: "invalid part_size".into() });
    }
    // Telegram has TWO upload endpoints: saveBigFilePart for files > 10 MB
    // and saveFilePart (+ md5 over ALL bytes) for files <= 10 MB. Small
    // uploads always run all parts (the md5 leaves no room for resume).
    let big = size > 10 * 1024 * 1024;
    // Crash-idempotency (review §3): a previously finalized document is
    // returned as-is — never upload the same object+replica twice.
    if let Some(doc) = journal.resume_uploaded() {
        tracing::info!("upload already finalized, reusing document {}", doc.document_id);
        return Ok(UploadJobState { uploaded: doc });
    }
    let key = GovernorKey { dc: 0, class: MethodClass::UploadWrite };
    let mut session_reset_used = false;
    let mut source_opt = Some(source);
    let (file_id, resumed_fid) = loop {
        // Resume only pairs a persisted file_id with its own ack bitmap.
        let resumed_fid = if big && !session_reset_used {
            journal.resume_file_id()
        } else {
            None
        };
        let candidate_id = resumed_fid.unwrap_or_else(|| {
            use rand::RngCore;
            let mut b = [0u8; 8];
            rand::rngs::OsRng.fill_bytes(&mut b);
            i64::from_be_bytes(b)
        });
        // begin_upload may replace the file id (server-side staging loss).
        let mut begin_attempt = 0u32;
        let mut last_err: Option<TelegramError> = None;
        let res = loop {
            if cancel.is_cancelled() {
                return Err(TelegramError::Cancelled);
            }
            governor.acquire_cancellable(key, &cancel, None).await?;
            match transport
                .begin_upload(candidate_id, resumed_fid.is_some(), size, cfg.part_size)
                .await
            {
                Ok(id) => break Ok(id),
                Err(e) if matches!(e, TelegramError::FloodWait { .. } | TelegramError::SpeedCapped { .. }) => {
                    if let TelegramError::FloodWait { wait_s } = e {
                        governor.on_flood_wait(key, wait_s);
                    } else if let TelegramError::SpeedCapped { wait_s } = e {
                        governor.on_speed_capped(key, wait_s);
                    }
                    last_err = Some(e);
                    begin_attempt += 1;
                }
                Err(e) if e.is_retriable() && begin_attempt < cfg.max_retries => {
                    last_err = Some(e);
                    begin_attempt += 1;
                }
                Err(e) => break Err(e),
            }
            if begin_attempt > cfg.max_retries {
                break Err(last_err.unwrap_or(TelegramError::Timeout(cfg.timeout_seconds)));
            }
        };
        match res {
            Ok(id) => break (id, resumed_fid),
            Err(TelegramError::PartsInvalid | TelegramError::PartMissing { .. })
                if !session_reset_used =>
            {
                session_reset_used = true;
                journal.reset_session();
                continue;
            }
            Err(e) => return Err(e),
        }
    };
    let source = source_opt.take().expect("source available");
    let total_parts = size.div_ceil(cfg.part_size as u64) as i32;
    let missing: Vec<u32> = if big && resumed_fid == Some(file_id) {
        let m = journal.resume_missing_parts(total_parts as u32);
        // M11.4 observability: make EXACT multipart pinpointing visible —
        // an operator (and the live test) can now prove that only the
        // journal's missing parts were retransmitted, never the acked ones.
        tracing::info!(
            "resume: file_id {file_id}, retransmitting exactly {} of {} part(s) \
             ({} already acked in the durable journal; never re-encrypting)",
            m.len(),
            total_parts,
            total_parts as usize - m.len()
        );
        m
    } else {
        (0..total_parts as u32).collect()
    };
    journal.note_state("uploading_parts");
    let is_resume = big && resumed_fid == Some(file_id);
    let shared = Arc::new(UploadShared {
        is_resume,
        source: tokio::sync::Mutex::new(source),
        reader_pos: AtomicU64::new(0),
        missing,
        next_missing: AtomicUsize::new(0),
        md5: Mutex::new(if big { None } else { Some(md5::Context::new()) }),
        gate: tokio::sync::Semaphore::new(cfg.inflight_parts.min(2).max(1)),
        limit: AtomicUsize::new(cfg.inflight_parts.min(2).max(1)),
        permit_debt: AtomicUsize::new(0),
        success_streak: AtomicUsize::new(0),
        child: CancellationToken::new(),
    });
    // Workers: enough headroom for the gate to grow to the configured max.
    let n_workers = cfg
        .inflight_parts
        .max(2)
        .min(shared.missing.len().max(1))
        .max(1);
    let mut handles = Vec::with_capacity(n_workers);
    for _ in 0..n_workers {
        let transport = Arc::clone(&transport);
        let governor = Arc::clone(&governor);
        let shared = Arc::clone(&shared);
        let journal = Arc::clone(&journal);
        let cancel = cancel.clone();
        let (file_id, total_parts, part_size, big, channel_id, max_inflight, timeout_s, max_retries) = (
            file_id,
            total_parts,
            cfg.part_size,
            big,
            channel.channel_id,
            cfg.inflight_parts,
            cfg.timeout_seconds,
            cfg.max_retries,
        );
        let stats = Arc::clone(&cfg.stats);
        let size = size;
        handles.push(tokio::spawn(async move {
            upload_worker(
                &*transport,
                &governor,
                &shared,
                &*journal,
                file_id,
                size,
                total_parts,
                part_size,
                big,
                channel_id,
                max_inflight,
                timeout_s,
                max_retries,
                stats,
                cancel,
            )
            .await
        }));
    }
    let mut first_err = None;
    for h in handles {
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                shared.child.cancel();
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
            Err(join) => {
                shared.child.cancel();
                if first_err.is_none() {
                    first_err = Some(TelegramError::Other(format!("worker panicked: {join}")));
                }
            }
        }
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    journal.note_state("posting_document");
    let md5_hex = if big {
        String::new()
    } else {
        let mut ctx = shared
            .md5
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(md5::Context::new);
        format!("{:x}", ctx.finalize())
    };
    // U9: persistent 64-bit random_id so SendMedia retries remain idempotent.
    let random_id: i64 = journal.resume_random_id().unwrap_or_else(|| {
        use rand::RngCore;
        let rid = rand::rngs::OsRng.next_u64() as i64;
        journal.note_random_id(rid);
        rid
    });
    // Finalization retries are engine-level (SendMedia can flood too).
    let mut fin_attempt = 0u32;
    let mut last_fin_err: Option<TelegramError> = None;
    let doc = loop {
        if cancel.is_cancelled() {
            return Err(TelegramError::Cancelled);
        }
        governor.acquire_cancellable(key, &cancel, None).await?;
        let res = tokio::time::timeout(
            Duration::from_secs(cfg.timeout_seconds),
            transport.finalize_upload(
                &channel,
                file_id,
                total_parts,
                big,
                &md5_hex,
                random_id,
                cancel.clone(),
            ),
        )
        .await;
        match res {
            Ok(Ok(doc)) => break doc,
            Ok(Err(e @ TelegramError::FloodWait { wait_s })) => {
                governor.on_flood_wait(key, wait_s);
                last_fin_err = Some(e);
                fin_attempt += 1;
            }
            Ok(Err(e @ TelegramError::SpeedCapped { wait_s })) => {
                governor.on_speed_capped(key, wait_s);
                last_fin_err = Some(e);
                fin_attempt += 1;
            }
            Ok(Err(e @ (TelegramError::PartsInvalid | TelegramError::PartMissing { .. }))) => {
                // U2: caller retries the object once with a clean session.
                journal.reset_session();
                return Err(e);
            }
            Ok(Err(e)) if e.is_retriable() && fin_attempt < cfg.max_retries => {
                last_fin_err = Some(e);
                fin_attempt += 1;
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                governor.note_slow(key);
                last_fin_err = Some(TelegramError::Timeout(cfg.timeout_seconds));
                fin_attempt += 1;
            }
        }
        if fin_attempt > cfg.max_retries {
            return Err(last_fin_err.unwrap_or(TelegramError::Timeout(cfg.timeout_seconds)));
        }
    };
    journal.note_uploaded(&doc);
    Ok(UploadJobState { uploaded: doc })
}

/// One worker of the bounded parallel upload pool. Holds a gate permit for
/// exactly one part at a time; reads its part under the source lock (in
/// ascending order), then sends it with per-part retry.
#[allow(clippy::too_many_arguments)]
async fn upload_worker(
    transport: &dyn TelegramTransport,
    governor: &TelegramGovernor,
    shared: &UploadShared,
    journal: &dyn UploadJournalSink,
    file_id: i64,
    size: u64,
    total_parts: i32,
    part_size: u32,
    big: bool,
    channel_id: i64,
    max_inflight: usize,
    timeout_s: u64,
    max_retries: u32,
    stats: Arc<UploadStats>,
    cancel: CancellationToken,
) -> Result<(), TelegramError> {
    let key = GovernorKey { dc: 0, class: MethodClass::UploadWrite };
    loop {
        if cancel.is_cancelled() || shared.child.is_cancelled() {
            return Err(TelegramError::Cancelled);
        }
        let gate_permit = match shared.gate.acquire().await {
            Ok(p) => p,
            Err(_) => return Err(TelegramError::Cancelled),
        };
        if shared.child.is_cancelled() {
            shared.release_gate_permit(gate_permit);
            return Err(TelegramError::Cancelled);
        }
        // U1 / P1-3: claim index AND read part under the same source lock so
        // lock order always equals part index order.
        let Some((part, bytes)) = claim_and_read(shared, part_size, size, total_parts).await? else {
            shared.release_gate_permit(gate_permit);
            return Ok(()); // no parts left for this worker
        };
        let want = bytes.len();
        // Send with per-part retry (individual parts, never the whole file).
        let mut attempt = 0u32;
        let send_res: Result<(), TelegramError> = loop {
            if cancel.is_cancelled() || shared.child.is_cancelled() {
                break Err(TelegramError::Cancelled);
            }
            tokio::select! {
                biased;
                _ = shared.child.cancelled() => break Err(TelegramError::Cancelled),
                res = governor.acquire_cancellable(key, &cancel, None) => {
                    if let Err(e) = res { break Err(e.into()); }
                }
            }
            let _permits = governor.acquire_upload(channel_id).await;
            let res = tokio::time::timeout(
                Duration::from_secs(timeout_s),
                transport.send_upload_part(
                    file_id,
                    part as i32,
                    total_parts,
                    bytes.clone(),
                    big,
                    cancel.clone(),
                ),
            )
            .await;
            match res {
                Ok(Ok(())) => {
                    journal.ack_part(file_id, part);
                    // v3.8 (§9.6.2/§T): run accounting
                    stats.parts_sent.fetch_add(1, Ordering::Relaxed);
                    if shared.is_resume {
                        stats.resumed_parts_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    stats.bytes_uploaded.fetch_add(want as u64, Ordering::Relaxed);
                    let streak = shared.success_streak.fetch_add(1, Ordering::SeqCst) + 1;
                    if streak % ADAPTIVE_GROW_EVERY == 0 {
                        shared.grow(max_inflight);
                    }
                    break Ok(());
                }
                Ok(Err(TelegramError::FloodWait { wait_s })) => {
                    governor.on_flood_wait(key, wait_s);
                    stats.flood_events.fetch_add(1, Ordering::Relaxed);
                    shared.success_streak.store(0, Ordering::SeqCst);
                    shared.shrink();
                }
                Ok(Err(TelegramError::SpeedCapped { wait_s })) => {
                    governor.on_speed_capped(key, wait_s);
                    stats.flood_events.fetch_add(1, Ordering::Relaxed);
                    shared.success_streak.store(0, Ordering::SeqCst);
                    shared.shrink();
                }
                Ok(Err(TelegramError::Migrate { dc })) => {
                    tracing::warn!("file migrate to DC {dc}, retrying part {part}");
                    attempt += 1;
                }
                Ok(Err(e @ TelegramError::Other(_))) if attempt < max_retries => {
                    // U8: bounded retry for transient transport errors before aborting siblings.
                    tracing::warn!("part {part} transport retry {attempt}: {e}");
                    stats.part_retries.fetch_add(1, Ordering::Relaxed);
                    attempt += 1;
                    let backoff = Duration::from_millis(100 * attempt as u64 + rand_jitter_ms(150));
                    tokio::time::sleep(backoff).await;
                }
                Ok(Err(e)) if e.is_retriable() && attempt < max_retries => {
                    tracing::warn!("part {part} retry {attempt}: {e}");
                    stats.part_retries.fetch_add(1, Ordering::Relaxed);
                    attempt += 1;
                    let backoff = Duration::from_millis(50 * attempt as u64 + rand_jitter_ms(100));
                    tokio::time::sleep(backoff).await;
                }
                Ok(Err(e)) => {
                    shared.child.cancel();
                    break Err(e);
                }
                Err(_) => {
                    // U7: timeout records slowness pacing without overwriting an active flood cooldown.
                    stats.part_retries.fetch_add(1, Ordering::Relaxed);
                    governor.note_slow(key);
                    attempt += 1;
                }
            }
            if attempt > max_retries {
                shared.child.cancel();
                break Err(TelegramError::Timeout(timeout_s));
            }
        };
        shared.release_gate_permit(gate_permit);
        send_res?;
    }
}

fn rand_jitter_ms(cap: u64) -> u64 {
    use rand::RngCore;
    rand::rngs::OsRng.next_u64() % cap.max(1)
}

/// Claim the next missing part AND read its bytes under the same source lock
/// (U1 / P1-3). Fails closed if the stream position ever exceeds `part_offset`.
async fn claim_and_read(
    shared: &UploadShared,
    part_size: u32,
    size: u64,
    total_parts: i32,
) -> Result<Option<(u32, Vec<u8>)>, TelegramError> {
    use tokio::io::AsyncReadExt;
    let mut src = shared.source.lock().await;
    let idx = shared.next_missing.fetch_add(1, Ordering::SeqCst);
    let Some(&part) = shared.missing.get(idx) else {
        return Ok(None);
    };
    let part_offset = part as u64 * part_size as u64;
    let mut pos = shared.reader_pos.load(Ordering::SeqCst);
    if pos > part_offset {
        return Err(TelegramError::Other("out-of-order part read".into()));
    }
    let want = if part as i32 == total_parts - 1 {
        (size - part_offset) as usize
    } else {
        part_size as usize
    };
    let mut scratch = vec![0u8; 64 * 1024];
    while pos < part_offset {
        let skip = ((part_offset - pos) as usize).min(scratch.len());
        let n = src
            .read(&mut scratch[..skip])
            .await
            .map_err(|e| TelegramError::Network(e.to_string()))?;
        if n == 0 {
            return Err(TelegramError::TruncatedPart);
        }
        pos += n as u64;
        shared.reader_pos.store(pos, Ordering::SeqCst);
    }
    let mut buf = vec![0u8; want];
    src.read_exact(&mut buf)
        .await
        .map_err(|_| TelegramError::TruncatedPart)?;
    shared.reader_pos.store(pos + want as u64, Ordering::SeqCst);
    if let Some(ctx) = shared.md5.lock().unwrap().as_mut() {
        ctx.consume(&buf);
    }
    Ok(Some((part, buf)))
}

// 3.9 §4.4: per-TASK read priority, read by self-governing transports
// (LiveTransport) at the RPC site. The engine's chunk workers scope their
// transport calls with the caller's priority so a BACKGROUND prefetch
// through the live transport also takes BACKGROUND admission inside it —
// the trait signature stays unchanged. Default outside a scope: Foreground.
tokio::task_local! {
    static TASK_READ_PRIORITY: crate::governor::ReadPriority;
}

/// The effective read priority of the current task (Foreground when no
/// engine scope is active — e.g. metadata sync document downloads).
pub fn current_read_priority() -> crate::governor::ReadPriority {
    TASK_READ_PRIORITY
        .try_with(|p| *p)
        .unwrap_or(crate::governor::ReadPriority::Foreground)
}

/// Default in-flight GetFile READ budget shared by every engine using the
/// same Telegram account (30.8 audit §4.2: without an account-wide read
/// semaphore, nested record×chunk worker pools can fan out to 16–64
/// concurrent GetFile calls and trigger the very flood-wait they cause).
pub const DEFAULT_GLOBAL_READ_INFLIGHT: usize = 12;

/// Singleflight coordinator for `refresh_file_reference`, keyed by EXACT
/// document identity `(channel_id, message_id, document_id)` (30.8 audit
/// §3.4). When N parallel GetFile chunk workers observe
/// FILE_REFERENCE_EXPIRED for the same document at once, exactly ONE
/// `channels.GetMessages` refresh is issued; the others await and reuse the
/// leader's result.
///
/// Generation semantics: a successful refresh is cached only while it is
/// strictly newer than what a caller already holds. A caller that observed
/// expiry while ALREADY using the cached reference invalidates it and starts
/// a fresh refresh generation — so a second expiry never reuses a stale
/// answer, and references are never shared across distinct messages.
pub struct RefreshGate {
    entries: Mutex<std::collections::HashMap<(i64, i64, String), Arc<RefreshEntry>>>,
    /// P1-1: latest refreshed DocumentRef per `(channel_id, message_id, document_id)`.
    latest_refs: Mutex<std::collections::HashMap<(i64, i64, String), DocumentRef>>,
}

struct RefreshEntry {
    state: tokio::sync::Mutex<RefreshState>,
    notify: tokio::sync::Notify,
}

#[derive(PartialEq)]
enum RefreshState {
    Idle,
    InFlight,
    Ready(DocumentRef),
}

impl Default for RefreshGate {
    fn default() -> Self {
        Self::new()
    }
}

impl RefreshGate {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(std::collections::HashMap::new()),
            latest_refs: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// P1-1: return the most recently refreshed DocumentRef for `key`, if any.
    pub fn latest(&self, key: &(i64, i64, String)) -> Option<DocumentRef> {
        self.latest_refs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    fn entry(&self, key: (i64, i64, String)) -> Arc<RefreshEntry> {
        let mut m = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        std::sync::Arc::clone(m.entry(key).or_insert_with(|| {
            Arc::new(RefreshEntry {
                state: tokio::sync::Mutex::new(RefreshState::Idle),
                notify: tokio::sync::Notify::new(),
            })
        }))
    }

    /// Refresh `doc`'s file reference, coalescing concurrent refreshes for
    /// the same document identity into one transport call. Cancel/deadline
    /// aware: a waiting follower aborts promptly; the leader's refresh runs
    /// under the caller's deadline.
    pub async fn refresh(
        &self,
        transport: &dyn TelegramTransport,
        doc: &DocumentRef,
        cancel: &CancellationToken,
        deadline: Option<std::time::Instant>,
    ) -> Result<DocumentRef, TelegramError> {
        let key = (doc.channel_id, doc.message_id, doc.document_id.clone());
        let entry = self.entry(key.clone());
        loop {
            let mut st = entry.state.lock().await;
            // Decide under the lock without consuming the cached result —
            // EVERY waiter for this generation reuses the same Ready value.
            enum Action {
                Fresh(DocumentRef),
                Invalidate,
                Wait,
                Lead,
            }
            let action = match &*st {
                // Generation invalidation: the cached result is exactly what
                // this caller already holds (and it STILL expired) — the
                // cache is stale; clear it so a NEW generation refreshes.
                RefreshState::Ready(prev)
                    if prev.file_reference == doc.file_reference
                        && prev.access_hash == doc.access_hash =>
                {
                    Action::Invalidate
                }
                RefreshState::Ready(fresh) => Action::Fresh(fresh.clone()),
                RefreshState::InFlight => Action::Wait,
                RefreshState::Idle => Action::Lead,
            };
            match action {
                Action::Fresh(fresh) => return Ok(fresh),
                Action::Invalidate => {
                    *st = RefreshState::Idle;
                    // fall through: re-evaluate as leader
                    continue;
                }
                Action::Wait => {
                    let mut notified = std::pin::pin!(entry.notify.notified());
                    drop(st);
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(TelegramError::Cancelled);
                        }
                        _ = &mut notified => {
                            continue;
                        }
                        _ = wait_for(deadline) => {
                            return Err(TelegramError::DeadlineExceeded);
                        }
                    }
                }
                Action::Lead => {
                    *st = RefreshState::InFlight;
                    drop(st);
                    // S2: reset-on-exit guard so dropping the leader never leaves
                    // the gate stuck InFlight.
                    struct ResetOnDrop(Arc<RefreshEntry>);
                    impl Drop for ResetOnDrop {
                        fn drop(&mut self) {
                            if let Ok(mut s) = self.0.state.try_lock() {
                                if *s == RefreshState::InFlight {
                                    *s = RefreshState::Idle;
                                    self.0.notify.notify_waiters();
                                }
                            }
                        }
                    }
                    let _reset = ResetOnDrop(Arc::clone(&entry));
                    let res = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(TelegramError::Cancelled),
                        _ = wait_for(deadline) => Err(TelegramError::DeadlineExceeded),
                        r = transport.refresh_file_reference(doc, cancel.clone(), deadline) => r,
                    };
                    drop(_reset);
                    let mut st = entry.state.lock().await;
                    match res {
                        Ok(fresh) => {
                            *st = RefreshState::Ready(fresh.clone());
                            self.latest_refs
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(key.clone(), fresh.clone());
                            entry.notify.notify_waiters();
                            return Ok(fresh);
                        }
                        Err(e) => {
                            *st = RefreshState::Idle;
                            entry.notify.notify_waiters();
                            return Err(e);
                        }
                    }
                }
            }
        }
    }
}

/// Sleep until `deadline` (or forever if None). Used inside `select!` arms.
async fn wait_for(deadline: Option<std::time::Instant>) {
    match deadline {
        Some(dl) => tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await,
        None => std::future::pending::<()>().await,
    }
}

#[derive(Debug, Clone)]
pub struct DownloadEngineConfig {
    // NOTE: 1048576 is NOT usable — a GetFile reply with a 1 MB blob overflows
    // the MTProto Message::MAX_BODY_SIZE frame limit and panics the
    // deserializer. Keep {262144, 524288}.
    pub part_bytes: u32,       // one of {262144, 524288}
    pub workers: usize,        // 1..=8 — record-level parallelism
    /// 30.8 audit §4.2: chunk-level GetFile parallelism PER RECORD is a
    /// SEPARATE knob from record-level `workers`. The previous code reused
    /// `workers` at both levels, multiplying concurrency (workers², up to
    /// 64 concurrent GetFile calls per HTTP range). Default 2 keeps a single
    /// record's 512 KiB chunks modest while record-level parallelism provides
    /// the aggregate speedup.
    pub chunk_workers: usize,  // 1..=4
    pub timeout_seconds: u64,  // 120
    pub max_retries: u32,
    /// Optional absolute deadline (seconds) covering governor waits and all
    /// retries for one record fetch. When None, callers derive a bound from
    /// `timeout_seconds * (max_retries + 1) + 15`.
    pub record_deadline_seconds: Option<u64>,
}

impl Default for DownloadEngineConfig {
    fn default() -> Self {
        Self {
            part_bytes: 524288,
            workers: 4,
            chunk_workers: 2,
            timeout_seconds: 120,
            max_retries: 4,
            record_deadline_seconds: None,
        }
    }
}

/// Fetch a byte range with automatic file-reference refresh on expiry,
/// flood-wait handling, and retry policy (SRD §9.5).
///
/// v3.6 (SB-101, review §7A): the aligned chunk requests run with BOUNDED
/// parallelism (`cfg.workers`, 1..=8) — one MiB segment of a 4 MiB record is
/// 8 sequential 512 KiB round-trips otherwise. Results are assembled in
/// OFFSET ORDER (`buffered`), so byte-exactness never depends on completion
/// order; each chunk keeps its own retry/file-reference-refresh loop.
pub async fn download_range_with_retry(
    transport: &dyn TelegramTransport,
    governor: &TelegramGovernor,
    doc: &DocumentRef,
    start: u64,
    length: u64,
    cfg: &DownloadEngineConfig,
    cancel: CancellationToken,
) -> Result<bytes::Bytes, TelegramError> {
    let deadline = cfg
        .record_deadline_seconds
        .map(|s| std::time::Instant::now() + Duration::from_secs(s.max(1)));
    download_range_with_retry_deadline(
        transport, governor, None, doc, start, length, cfg, cancel, deadline,
    )
    .await
}

/// Same as [`download_range_with_retry`], enforcing an explicit absolute
/// `deadline` across both governor cooldown waits and per-request retry loops.
/// `refresh_gate` (when supplied) coalesces concurrent file-reference
/// refreshes for the same document across all parallel chunk workers.
#[allow(clippy::too_many_arguments)]
pub async fn download_range_with_retry_deadline(
    transport: &dyn TelegramTransport,
    governor: &TelegramGovernor,
    refresh_gate: Option<&RefreshGate>,
    doc: &DocumentRef,
    start: u64,
    length: u64,
    cfg: &DownloadEngineConfig,
    cancel: CancellationToken,
    deadline: Option<std::time::Instant>,
) -> Result<bytes::Bytes, TelegramError> {
    download_range_with_priority(
        transport, governor, refresh_gate, doc, start, length, cfg, cancel,
        deadline, crate::governor::ReadPriority::Foreground,
    )
    .await
}

/// 3.9 (audit §4.4 / patch 2.5): priority-aware variant. `Background`
/// callers (prefetch, integrity scans) never wait for admission — they
/// yield immediately (`TelegramError::BackgroundYielded`) when a cooldown
/// is active or a foreground acquire is blocked, so active playback/seek
/// always wins the account read budget.
///
/// 3.9 (audit §4.1 completed): when the transport SELF-GOVERNS
/// (`account_governor() = Some`, i.e. LiveTransport), all external gating
/// and cooldown recording here is SKIPPED — the transport's own governor
/// (which callers share via `account_governor()`) enforces admission and
/// records cooldowns at the RPC site, covering discovery/sync traffic too.
#[allow(clippy::too_many_arguments)]
pub async fn download_range_with_priority(
    transport: &dyn TelegramTransport,
    governor: &TelegramGovernor,
    refresh_gate: Option<&RefreshGate>,
    doc: &DocumentRef,
    start: u64,
    length: u64,
    cfg: &DownloadEngineConfig,
    cancel: CancellationToken,
    deadline: Option<std::time::Instant>,
    priority: crate::governor::ReadPriority,
) -> Result<bytes::Bytes, TelegramError> {
    let key = GovernorKey { dc: 0, class: MethodClass::GetFileRead };
    // Self-governing transport (LiveTransport): it enforces admission AND
    // records cooldowns internally — external gating here would double-acquire
    // the shared read budget.
    let self_governing = transport.account_governor().is_some();
    let end = start + length;
    // Precompute each chunk's CONTRIBUTING interval once (the sequential
    // delivered_end cursor was only guarding double-copy of overlapping
    // segment-edge anchors — dedup statically instead).
    let mut plans: Vec<(u64, u32, u64, usize)> = Vec::new(); // (off, limit, lo, want)
    let mut cursor = start;
    for (off, limit) in download_aligned_ranges(start, end) {
        let lo = off.max(cursor);
        let hi = (off + limit as u64).min(end);
        if hi > lo {
            plans.push((off, limit, lo, (hi - lo) as usize));
            cursor = hi;
        }
    }
    if plans.is_empty() {
        return Ok(bytes::Bytes::new());
    }
    // Fetch with bounded parallelism, yield IN OFFSET ORDER.
    // 30.8 audit §4.2: chunk-level parallelism is SEPARATE from the
    // record-level `workers` knob — the old code reused it, multiplying
    // concurrency to workers² per HTTP range.
    use futures::StreamExt;
    let chunk_workers = cfg.chunk_workers.clamp(1, 4);
    let mut stream = futures::stream::iter(plans.into_iter().map(|(off, limit, lo, want)| {
        let governor = governor;
        let transport = transport;
        let refresh_gate = refresh_gate;
        let mut current = doc.clone();
        let cancel = cancel.clone();
        async move {
            let mut attempt = 0u32;
            let mut ref_attempts = 0u32;
            let chunk = loop {
                if cancel.is_cancelled() {
                    return Err(TelegramError::Cancelled);
                }
                if let Some(dl) = deadline {
                    if std::time::Instant::now() >= dl {
                        return Err(TelegramError::DeadlineExceeded);
                    }
                }
                // Cooldown wait — FOREGROUND ONLY. Background callers never
                // wait: the fast-fail read admission below checks the same
                // cooldown state and yields immediately instead.
                if priority.is_foreground() {
                    governor.acquire_cancellable(key, &cancel, deadline).await?;
                }
                let per_req = Duration::from_secs(cfg.timeout_seconds);
                let wait_dur = match deadline {
                    Some(dl) => {
                        let rem = dl.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() {
                            return Err(TelegramError::DeadlineExceeded);
                        }
                        per_req.min(rem)
                    }
                    None => per_req,
                };
                // 30.8 audit §4.2 / 3.9 §4.4: account-wide GetFile READ
                // admission. Foreground waits (cancellable/deadline-aware);
                // BACKGROUND never waits — it yields immediately when a
                // cooldown is active, a foreground acquire is blocked, or
                // no permit is free. A self-governing transport skips this
                // entirely (it admits at the RPC site).
                let read_permit = if self_governing {
                    None
                } else if priority.is_foreground() {
                    Some(governor.acquire_read_cancellable(key.dc, &cancel, deadline).await?)
                } else {
                    Some(governor.try_acquire_read_background(key.dc)?)
                };
                let res = tokio::time::timeout(
                    wait_dur,
                    TASK_READ_PRIORITY.scope(priority, transport.download_range(&current, off, limit, cancel.clone())),
                )
                .await;
                drop(read_permit);
                match res {
                    Ok(Ok(b)) => {
                        // P0-3 / S1: short EOF replies (`precise: false`) are valid
                        // when they cover [lo, lo + want); never record a flood cooldown.
                        if (b.len() as u64) < limit as u64 {
                            let need = (lo - off) as usize + want;
                            if b.len() >= need {
                                break b;
                            }
                            attempt += 1;
                            if attempt > cfg.max_retries {
                                break b;
                            }
                            tokio::time::sleep(Duration::from_millis(200 * attempt as u64)).await;
                            continue;
                        }
                        break b;
                    }
                    Ok(Err(TelegramError::FloodWait { wait_s })) => {
                        if !self_governing {
                            governor.on_flood_wait(key, wait_s);
                        }
                    }
                    Ok(Err(TelegramError::SpeedCapped { wait_s })) => {
                        if !self_governing {
                            governor.on_speed_capped(key, wait_s);
                        }
                    }
                    Ok(Err(TelegramError::CdnRedirect)) => {
                        // S7: bound redirect retries so we cannot spin until deadline.
                        attempt += 1;
                        tracing::warn!("cdn redirect at offset {off}, attempt {attempt}");
                        if attempt > cfg.max_retries {
                            return Err(TelegramError::CdnRedirect);
                        }
                    }
                    Ok(Err(TelegramError::Migrate { dc })) => {
                        tracing::error!(
                            "document lives on DC {dc} (FILE_MIGRATE_X) — failing fast instead of retrying the same DC"
                        );
                        return Err(TelegramError::Migrate { dc });
                    }
                    Ok(Err(TelegramError::FileReferenceExpired)) => {
                        if ref_attempts >= 2 {
                            return Err(TelegramError::FileReferenceExpired);
                        }
                        if !priority.is_foreground() {
                            return Err(TelegramError::FileReferenceExpired);
                        }
                        if cancel.is_cancelled() {
                            return Err(TelegramError::Cancelled);
                        }
                        if let Some(dl) = deadline {
                            if std::time::Instant::now() >= dl {
                                return Err(TelegramError::DeadlineExceeded);
                            }
                        }
                        ref_attempts += 1;
                        current = match refresh_gate {
                            Some(gate) => gate.refresh(transport, &current, &cancel, deadline).await?,
                            None => transport.refresh_file_reference(&current, cancel.clone(), deadline).await?,
                        };
                        continue;
                    }
                    Ok(Err(e)) if e.is_retriable() && attempt < cfg.max_retries => {
                        tracing::warn!("download retry {attempt} at {off}: {e}");
                        attempt += 1;
                    }
                    Ok(Err(e)) => return Err(e),
                    Err(_) => {
                        if deadline.map(|dl| std::time::Instant::now() >= dl).unwrap_or(false) {
                            return Err(TelegramError::DeadlineExceeded);
                        }
                        governor.on_flood_wait(key, 1);
                        attempt += 1;
                        if attempt > cfg.max_retries {
                            return Err(TelegramError::Timeout(cfg.timeout_seconds));
                        }
                    }
                }
                if attempt > cfg.max_retries {
                    return Err(TelegramError::Timeout(cfg.timeout_seconds));
                }
            };
            // trim to this chunk's contributing interval (segment-edge
            // anchors); panic-safe: a persistent short reply surfaces as a
            // retriable error instead of an index-out-of-bounds panic.
            let s = (lo - off) as usize;
            if chunk.len() >= s + want {
                let sl = chunk.slice(s..s + want);
                Ok(sl)
            } else {
                Err(TelegramError::Other(format!(
                    "short GetFile reply at offset {off}: got {} bytes, need {}",
                    chunk.len(), s + want
                )))
            }
        }
    }))
    .buffered(chunk_workers);
    let mut out = bytes::BytesMut::with_capacity(length as usize);
    while let Some(res) = stream.next().await {
        out.extend_from_slice(&res?);
    }
    Ok(out.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_never_straddles_mib() {
        for start in [0u64, 1, 4095, 4096, 1048575, 1048576, 1048577, 2097151] {
            for len in [1u64, 4095, 4096, 100000, 1048576, 1048577, 2097152] {
                let ranges = download_aligned_ranges(start, start + len);
                assert!(!ranges.is_empty());
                for (off, limit) in &ranges {
                    assert_eq!(off % 4096, 0, "offset aligned at {off}");
                    assert_eq!(limit % 4096, 0, "limit aligned");
                    assert_eq!(1048576 % limit, 0, "1MiB % limit == 0");
                    assert_eq!(
                        off / 1048576,
                        (off + *limit as u64 - 1) / 1048576,
                        "no MiB straddle at {off}+{limit}"
                    );
                }
                // coverage: requested range must be fully covered by responses
                let mut covered: u64 = 0;
                for (off, limit) in &ranges {
                    let a = (*off as u64).max(start);
                    let b = (*off + *limit as u64).min(start + len);
                    if b > a && a <= covered.max(a) {
                        covered = covered.max(b);
                    }
                }
                assert!(covered - start.min(start + len) >= len, "covered {covered} >= {len} for [{start},+{len}]");
            }
        }
    }

    #[test]
    fn single_mib_range_is_two_requests() {
        // 1 MiB GetFile requests are forbidden: a 1 MB reply blob overflows
        // MTProto Message::MAX_BODY_SIZE (see LEGAL_LIMITS note) — the range
        // must split into two 512 KB requests.
        let r = download_aligned_ranges(0, 1048576);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], (0, 524288));
        assert_eq!(r[1], (524288, 524288));
    }

    #[tokio::test]
    async fn s1_p0_3_real_eof_tail_no_flood() {
        let mt = Arc::new(crate::mock::MockTransport::new());
        mt.set_faults(crate::mock::Faults { real_eof: true, ..Default::default() });
        let ch = mt.add_channel("eof");
        let gov = Arc::new(TelegramGovernor::new());
        let data = vec![42u8; 600_000];
        struct NoopJ;
        impl UploadJournalSink for NoopJ {
            fn ack_part(&self, _: i64, _: u32) {}
            fn note_state(&self, _: &str) {}
            fn note_uploaded(&self, _: &UploadedDocument) {}
            fn resume_file_id(&self) -> Option<i64> { None }
            fn resume_next_part(&self) -> u32 { 0 }
        }
        let up = upload_engine(
            mt.clone(),
            gov.clone(),
            ch,
            Box::new(std::io::Cursor::new(data.clone())),
            data.len() as u64,
            &UploadEngineConfig::default(),
            Arc::new(NoopJ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let doc = DocumentRef {
            channel_id: up.uploaded.channel_id,
            message_id: up.uploaded.message_id,
            document_id: up.uploaded.document_id,
            access_hash: up.uploaded.access_hash,
            file_reference: up.uploaded.file_reference_b64,
        };
        let calls_before = mt.calls();
        let tail = download_range_with_retry(
            mt.as_ref(),
            &gov,
            &doc,
            524_288,
            data.len() as u64 - 524_288,
            &DownloadEngineConfig::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(tail.as_ref(), &data[524_288..]);
        assert_eq!(mt.calls() - calls_before, 1);
        assert_eq!(
            gov.diagnostics(GovernorKey { dc: 0, class: MethodClass::GetFileRead }).flood_wait_count,
            0
        );
    }

    #[tokio::test]
    async fn s2_dropped_refresh_leader_resets_gate() {
        use std::sync::atomic::AtomicUsize;
        struct SlowRefTransport {
            calls: AtomicUsize,
            started: tokio::sync::Notify,
        }
        #[async_trait::async_trait]
        impl TelegramTransport for SlowRefTransport {
            async fn login(&mut self, _: &str, _: &str, _: &str) -> Result<(), TelegramError> { Ok(()) }
            async fn resolve_or_join_channel(&self, _: &str) -> Result<crate::types::ChannelRef, TelegramError> { unreachable!() }
            async fn begin_upload(&self, id: i64, _: bool, _: u64, _: u32) -> Result<i64, TelegramError> { Ok(id) }
            async fn send_upload_part(&self, _: i64, _: i32, _: i32, _: Vec<u8>, _: bool, _: CancellationToken) -> Result<(), TelegramError> { Ok(()) }
            async fn finalize_upload(&self, _: &crate::types::ChannelRef, _: i64, _: i32, _: bool, _: &str, _: i64, _: CancellationToken) -> Result<UploadedDocument, TelegramError> { unreachable!() }
            async fn download_range(&self, _: &DocumentRef, _: u64, _: u32, _: CancellationToken) -> Result<bytes::Bytes, TelegramError> { unreachable!() }
            async fn refresh_file_reference(&self, doc: &DocumentRef, _: CancellationToken, _: Option<std::time::Instant>) -> Result<DocumentRef, TelegramError> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    self.started.notify_one();
                    std::future::pending::<()>().await;
                }
                let mut d = doc.clone();
                d.file_reference = "fresh".into();
                Ok(d)
            }
            async fn send_document_named(&self, _: &crate::types::ChannelRef, _: &str, _: Vec<u8>, _: CancellationToken) -> Result<UploadedDocument, TelegramError> { unreachable!() }
            async fn list_metadata_messages(&self, _: &crate::types::ChannelRef, _: i64, _: u32, _: CancellationToken) -> Result<Vec<(i64, Vec<u8>)>, TelegramError> { Ok(vec![]) }
            async fn list_dialog_channels(&self) -> Result<Vec<crate::types::DialogChannel>, TelegramError> { Ok(vec![]) }
            async fn re_resolve_channel(&self, _: i64, _: CancellationToken, _: Option<std::time::Instant>) -> Result<i64, TelegramError> { Ok(0) }
        }
        let t = Arc::new(SlowRefTransport {
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
        });
        let gate = Arc::new(RefreshGate::new());
        let doc = DocumentRef {
            channel_id: 1,
            message_id: 2,
            document_id: "3".into(),
            access_hash: "4".into(),
            file_reference: "old".into(),
        };
        let t1 = t.clone();
        let g1 = gate.clone();
        let d1 = doc.clone();
        let ct = CancellationToken::new();
        // Box::pin (not tokio::pin!): `drop(fut)` must actually DROP the
        // leader future so the S2 ResetOnDrop guard releases the gate.
        let mut fut = Box::pin(g1.refresh(t1.as_ref(), &d1, &ct, None));
        tokio::select! {
            _ = &mut fut => panic!("first leader should hang"),
            _ = t.started.notified() => {}
        }
        drop(fut);
        let fresh = gate.refresh(t.as_ref(), &doc, &CancellationToken::new(), None).await.unwrap();
        assert_eq!(fresh.file_reference, "fresh");
        assert_eq!(gate.latest(&(1, 2, "3".into())).unwrap().file_reference, "fresh");
    }

    #[tokio::test]
    async fn u1_parallel_upload_byte_exact() {
        struct NoopJ;
        impl UploadJournalSink for NoopJ {
            fn ack_part(&self, _: i64, _: u32) {}
            fn note_state(&self, _: &str) {}
            fn note_uploaded(&self, _: &UploadedDocument) {}
            fn resume_file_id(&self) -> Option<i64> { None }
            fn resume_next_part(&self) -> u32 { 0 }
        }
        let data: Vec<u8> = (0..(20 * 1024 * 1024)).map(|i| (i * 31) as u8).collect();
        let mt = Arc::new(crate::mock::MockTransport::new());
        let ch = mt.add_channel("u1");
        let gov = Arc::new(TelegramGovernor::new());
        let cfg = UploadEngineConfig { inflight_parts: 3, ..Default::default() };
        let up = upload_engine(
            mt.clone(),
            gov,
            ch,
            Box::new(std::io::Cursor::new(data.clone())),
            data.len() as u64,
            &cfg,
            Arc::new(NoopJ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let fid: i64 = up.uploaded.document_id.parse().unwrap();
        let mut rebuilt = Vec::with_capacity(data.len());
        for (_, b) in mt.uploaded_parts(fid) {
            rebuilt.extend_from_slice(&b);
        }
        assert_eq!(rebuilt, data);
    }
}
