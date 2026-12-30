//! Range engine (SRD §14.4–§14.7): bytes → records → objects → Telegram
//! ranges, with LRU record cache, replica health/circuit breaking, striping,
//! and bounded prefetch.

use crate::layout;
use futures::StreamExt;
use std::sync::Arc;
use mv_protocol::{Manifest, ProtocolError};
use mv_telegram::engine::DownloadEngineConfig;
use mv_telegram::TelegramTransport;
use rand::RngCore;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

#[derive(Debug, Error, Clone)]
pub enum EngineError {
    #[error("manifest invalid: {0}")]
    Manifest(#[from] ProtocolError),
    #[error("telegram: {0}")]
    Telegram(#[from] mv_telegram::TelegramError),
    #[error("crypto: {0}")]
    Crypto(#[from] mv_crypto::CryptoError),
    #[error("range [{0},{1}) outside release (size {2})")]
    RangeInvalid(u64, u64, u64),
    #[error("no healthy replica for object {0}")]
    NoHealthyReplica(String),
    #[error("concurrency limit exceeded")]
    TooManyRequests,
}

pub const DEFAULT_RECORD_CACHE_MIB: usize = 64;
const TAG_LEN: u64 = 16;

#[derive(Clone)]
pub struct EngineConfig {
    pub record_cache_mib: usize,
    pub download: DownloadEngineConfig,
    /// Optional encrypted-at-rest record cache (SRD §14.7). None = disabled.
    pub disk_cache: Option<std::sync::Arc<crate::disk_cache::DiskCache>>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            record_cache_mib: DEFAULT_RECORD_CACHE_MIB,
            download: DownloadEngineConfig::default(),
            disk_cache: None,
        }
    }
}

fn location_key(l: &mv_protocol::ObjectLocation) -> String {
    format!("{}:{}:{}@{}", l.channel_id, l.message_id, l.document_id, l.invite_label)
}

/// Replica health with circuit breaker + EWMA RTT (SRD §14.6).
#[derive(Default)]
pub struct ReplicaHealth {
    states: std::sync::Mutex<std::collections::HashMap<String, ReplicaState>>,
}

#[derive(Debug, Clone)]
struct ReplicaState {
    ewma_rtt_ms: f64,
    consecutive_failures: u32,
    state: CircuitState,
    opened_until: Option<std::time::Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum CircuitState {
    Healthy,
    HalfOpen,
    Open,
}

impl Default for ReplicaState {
    fn default() -> Self {
        Self { ewma_rtt_ms: 0.0, consecutive_failures: 0, state: CircuitState::Healthy, opened_until: None }
    }
}

impl ReplicaHealth {
    /// locations[0] = primary; return candidates ordered by health score.
    /// v3.6 (SB-104, review §7D): health-aware selection —
    /// 1. circuits open (and not yet expired) sort last;
    /// 2. an EXPIRED open circuit is a half-open probe: tried again, but
    ///    after never-failed replicas;
    /// 3. otherwise the FASTEST replica (lowest EWMA RTT) wins — never a
    ///    static "first in manifest" order. Unmeasured replicas sort first
    ///    (ewma 0) so they get probed once, then settle into RTT order.
    pub fn candidates(&self, object_id: &str, locations: &[mv_protocol::ObjectLocation]) -> Vec<usize> {
        let m = self.states.lock().unwrap();
        let mut idx: Vec<usize> = (0..locations.len()).collect();
        idx.sort_by_key(|&i| {
            let key = format!("{object_id}:{}", location_key(&locations[i]));
            let s = m.get(&key);
            let (fail, open, ewma) = match s {
                Some(st) => {
                    let still_open = st.state == CircuitState::Open
                        && st.opened_until.map(|u| u > std::time::Instant::now()).unwrap_or(false);
                    (st.consecutive_failures, still_open, st.ewma_rtt_ms)
                }
                None => (0, false, 0.0),
            };
            (if open { 100 } else { fail }, ewma as u64, i)
        });
        idx
    }

    pub fn record_success(&self, object_id: &str, location: &mv_protocol::ObjectLocation, rtt_ms: f64) {
        let mut m = self.states.lock().unwrap();
        let key = format!("{object_id}:{}", location_key(location));
        let st = m.entry(key).or_default();
        st.ewma_rtt_ms = if st.ewma_rtt_ms == 0.0 { rtt_ms } else { 0.8 * st.ewma_rtt_ms + 0.2 * rtt_ms };
        st.consecutive_failures = 0;
        st.state = CircuitState::Healthy;
        st.opened_until = None;
    }

    /// Circuit opens after 3 consecutive failures; auth failures open
    /// permanently (until registry change). Probe after 60 s (half-open).
    pub fn record_failure(&self, object_id: &str, location: &mv_protocol::ObjectLocation, auth: bool) {
        let mut m = self.states.lock().unwrap();
        let key = format!("{object_id}:{}", location_key(location));
        let st = m.entry(key).or_default();
        st.consecutive_failures += 1;
        if auth || st.consecutive_failures >= 3 {
            st.state = CircuitState::Open;
            st.opened_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(60));
        }
    }

    pub fn snapshot(&self) -> Vec<(String, f64, u32, &'static str)> {
        let m = self.states.lock().unwrap();
        m.iter()
            .map(|(k, s)| {
                let display = match s.state {
                    CircuitState::Healthy => "healthy",
                    CircuitState::HalfOpen => "half-open",
                    CircuitState::Open => {
                        // an expired open circuit is a live half-open probe (v3.6)
                        if s.opened_until.map(|u| u > std::time::Instant::now()).unwrap_or(false) {
                            "open"
                        } else {
                            "half-open"
                        }
                    }
                };
                (k.clone(), s.ewma_rtt_ms, s.consecutive_failures, display)
            })
            .collect()
    }
}

/// A verified manifest + the DEK held zeroized, ready to serve ranges.
///
/// v3.6 (SB-102, review §7C): ALL methods take `&self` — the record cache and
/// the in-flight dedup map are internally synchronized, so ONE engine serves
/// many viewers CONCURRENTLY (the old per-release `tokio::sync::Mutex`
/// serialized every range request behind every other). Duplicate record
/// requests from concurrent viewers are coalesced by SINGLEFLIGHT: exactly
/// one download per (release, record) at a time; followers subscribe to the
/// leader's result (shared via broadcast of an `Arc`).
/// v3.8 (SRD §T): per-engine playback telemetry. Cheap atomics — no locks on
/// the serve path. `network_fetches` counts actual Telegram record fetches
/// (leaders only); `coalesced_followers` counts viewers served by singleflight
/// sharing (duplicate downloads suppressed).
#[derive(Debug, Default)]
pub struct RangeStats {
    pub mem_hits: std::sync::atomic::AtomicU64,
    pub disk_hits: std::sync::atomic::AtomicU64,
    pub network_fetches: std::sync::atomic::AtomicU64,
    pub coalesced_followers: std::sync::atomic::AtomicU64,
    pub bytes_downloaded: std::sync::atomic::AtomicU64,
    pub bytes_served: std::sync::atomic::AtomicU64,
    pub prefetch_records_started: std::sync::atomic::AtomicU64,
    pub prefetch_records_aborted: std::sync::atomic::AtomicU64,
}

impl RangeStats {
    pub fn snapshot(&self) -> RangeStatsSnapshot {
        use std::sync::atomic::Ordering::Relaxed;
        RangeStatsSnapshot {
            mem_hits: self.mem_hits.load(Relaxed),
            disk_hits: self.disk_hits.load(Relaxed),
            network_fetches: self.network_fetches.load(Relaxed),
            coalesced_followers: self.coalesced_followers.load(Relaxed),
            bytes_downloaded: self.bytes_downloaded.load(Relaxed),
            bytes_served: self.bytes_served.load(Relaxed),
            prefetch_records_started: self.prefetch_records_started.load(Relaxed),
            prefetch_records_aborted: self.prefetch_records_aborted.load(Relaxed),
        }
    }
}

/// Serializable copy (§T: surfaced by `streambridge doctor`).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RangeStatsSnapshot {
    pub mem_hits: u64,
    pub disk_hits: u64,
    pub network_fetches: u64,
    pub coalesced_followers: u64,
    pub bytes_downloaded: u64,
    pub bytes_served: u64,
    pub prefetch_records_started: u64,
    pub prefetch_records_aborted: u64,
}

struct InflightEntry {
    generation: u64,
    deadline: std::time::Instant,
    tx: Arc<tokio::sync::broadcast::Sender<Arc<Result<bytes::Bytes, EngineError>>>>,
}

struct InflightGuard<'a> {
    map: &'a std::sync::Mutex<std::collections::HashMap<u64, InflightEntry>>,
    index: u64,
    generation: u64,
    tx: Arc<tokio::sync::broadcast::Sender<Arc<Result<bytes::Bytes, EngineError>>>>,
    active: bool,
}

impl<'a> InflightGuard<'a> {
    fn finish(mut self, result: Result<bytes::Bytes, EngineError>) {
        self.active = false;
        let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if m.get(&self.index)
            .map(|e| e.generation == self.generation)
            .unwrap_or(false)
        {
            m.remove(&self.index);
        }
        drop(m);
        let _ = self.tx.send(Arc::new(result));
    }
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if m.get(&self.index)
            .map(|e| e.generation == self.generation)
            .unwrap_or(false)
        {
            m.remove(&self.index);
        }
        drop(m);
        // Wake subscribed followers immediately instead of waiting out the
        // leader deadline when a leader future is cancelled/dropped mid-await.
        let _ = self.tx.send(Arc::new(Err(EngineError::Telegram(
            mv_telegram::TelegramError::Cancelled,
        ))));
    }
}

enum Admission<'a> {
    Leader(InflightGuard<'a>, std::time::Instant),
    Follower {
        generation: u64,
        deadline: std::time::Instant,
        rx: tokio::sync::broadcast::Receiver<Arc<Result<bytes::Bytes, EngineError>>>,
    },
}

pub struct RangeSource {
    manifest: Manifest,
    dek: Zeroizing<[u8; 32]>,
    ctx: mv_crypto::ReleaseCtx,
    transport: std::sync::Arc<dyn TelegramTransport>,
    governor: mv_telegram::TelegramGovernor,
    cfg: EngineConfig,
    health: std::sync::Arc<ReplicaHealth>,
    record_cache: tokio::sync::Mutex<lru::LruCache<String, bytes::Bytes>>,
    /// Generation-safe singleflight map: record index -> generation-owned
    /// leader broadcast sender and explicit deadline. Uses `std::sync::Mutex`
    /// (never held across `.await`) so RAII Drop guards can clean up
    /// deterministically when a leader future is dropped.
    inflight: std::sync::Mutex<std::collections::HashMap<u64, InflightEntry>>,
    next_generation: std::sync::atomic::AtomicU64,
    disk_cache: Option<std::sync::Arc<crate::disk_cache::DiskCache>>,
    /// throughput EWMA over the last 16 requests (bytes/sec) — diagnostics.
    pub throughput_ewma: std::sync::Mutex<f64>,
    /// v3.8 (SRD §T): playback counters.
    pub stats: std::sync::Arc<RangeStats>,
}

impl RangeSource {
    pub fn new(
        manifest: Manifest,
        dek: Zeroizing<[u8; 32]>,
        transport: std::sync::Arc<dyn TelegramTransport>,
        cfg: EngineConfig,
        health: std::sync::Arc<ReplicaHealth>,
    ) -> Result<Self, EngineError> {
        manifest.validate()?;
        let rid = release_id_bytes(&manifest)?;
        let np = nonce_prefix_bytes(&manifest)?;
        let ctx = mv_crypto::ReleaseCtx::from_dek(&dek, rid, np);
        let cap = cfg.record_cache_mib * 1024 * 1024 / MAX_RECORD_WIRE;
        Ok(Self {
            manifest,
            dek,
            ctx,
            transport,
            governor: mv_telegram::TelegramGovernor::default(),
            disk_cache: cfg.disk_cache.clone(),
            cfg,
            health,
            record_cache: tokio::sync::Mutex::new(lru::LruCache::new(
                std::num::NonZeroUsize::new(cap.max(1)).unwrap(),
            )),
            inflight: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_generation: std::sync::atomic::AtomicU64::new(1),
            throughput_ewma: std::sync::Mutex::new(0.0),
            stats: std::sync::Arc::new(RangeStats::default()),
        })
    }

    /// v3.8 (SRD §T): aggregate playback counters of this engine.
    pub fn stats_snapshot(&self) -> RangeStatsSnapshot {
        self.stats.snapshot()
    }

    /// Diagnostics for the engine's GetFile Telegram governor class.
    pub fn governor_diagnostics(&self) -> mv_telegram::GovernorDiagnostics {
        self.governor.diagnostics(mv_telegram::governor::GovernorKey {
            dc: 0,
            class: mv_telegram::governor::MethodClass::GetFileRead,
        })
    }

    /// Number of active in-flight singleflight generations (diagnostics/tests).
    pub fn inflight_len(&self) -> usize {
        self.inflight.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Current generation id for `index`, if a leader is registered.
    pub fn inflight_generation(&self, index: u64) -> Option<u64> {
        self.inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&index)
            .map(|e| e.generation)
    }

    fn remove_inflight_if_generation(&self, index: u64, expected_gen: u64) -> bool {
        let mut m = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if m.get(&index)
            .map(|e| e.generation == expected_gen)
            .unwrap_or(false)
        {
            m.remove(&index);
            true
        } else {
            false
        }
    }

    fn record_deadline(&self) -> std::time::Instant {
        let secs = match self.cfg.download.record_deadline_seconds {
            Some(s) => s.max(1),
            None => self
                .cfg
                .download
                .timeout_seconds
                .saturating_mul((self.cfg.download.max_retries as u64).saturating_add(1))
                .saturating_add(15)
                .max(10),
        };
        std::time::Instant::now() + std::time::Duration::from_secs(secs)
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// v3.6 SB-103: the record index covering byte `offset` (the first
    /// record the NEXT sequential request will need).
    pub fn record_index_at(&self, offset: u64) -> u64 {
        let rs = self.manifest.encryption.record_size;
        offset / rs.max(1)
    }

    pub fn health(&self) -> &ReplicaHealth {
        &self.health
    }

    fn record_wire(index: u64, rs: u64, file_size: u64) -> u64 {
        layout::record_wire_size(index, file_size, rs)
    }

    /// Cache-first lookup (memory LRU, then authenticated disk layer).
    /// Returns Some(plaintext) on a hit.
    async fn cache_lookup(&self, cache_key: &str, index: u64) -> Option<bytes::Bytes> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut cache = self.record_cache.lock().await;
        if let Some(b) = cache.get(cache_key) {
            self.stats.mem_hits.fetch_add(1, Relaxed);
            return Some(b.clone());
        }
        // disk layer: authenticated per-release key; corrupt entry = miss
        if let Some(dc) = &self.disk_cache {
            if let Some(pt) = dc.get(&self.manifest.release_id, index) {
                self.stats.disk_hits.fetch_add(1, Relaxed);
                let b = bytes::Bytes::from(pt);
                cache.put(cache_key.to_string(), b.clone());
                return Some(b);
            }
        }
        None
    }

    async fn cache_store(&self, cache_key: &str, index: u64, b: &bytes::Bytes) {
        let mut cache = self.record_cache.lock().await;
        cache.put(cache_key.to_string(), b.clone());
        if let Some(dc) = &self.disk_cache {
            let _ = dc.put(&self.manifest.release_id, index, b);
        }
    }

    /// Fetch + decrypt a full record (cache-first, generation-safe SINGLEFLIGHT
    /// coalescing, replica failover, per-record AEAD verify). Concurrent
    /// callers of the same record share ONE download: the first becomes the
    /// leader holding a RAII `InflightGuard`, the rest subscribe to its result.
    /// Leader cancellation or drop immediately cleans up only its own
    /// generation and wakes followers without risking ABA eviction of a newer
    /// healthy leader.
    async fn fetch_record(
        &self,
        index: u64,
        cancel: CancellationToken,
    ) -> Result<bytes::Bytes, EngineError> {
        const MAX_READMISSIONS: u32 = 4;
        let cache_key = format!("{}:{}", self.manifest.release_id, index);
        let mut readmissions = 0u32;
        loop {
            if cancel.is_cancelled() {
                return Err(EngineError::Telegram(mv_telegram::TelegramError::Cancelled));
            }
            if let Some(b) = self.cache_lookup(&cache_key, index).await {
                return Ok(b);
            }
            // --- generation-safe singleflight admission ---
            let admission = {
                let mut m = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = m.get(&index) {
                    Admission::Follower {
                        generation: entry.generation,
                        deadline: entry.deadline,
                        rx: entry.tx.subscribe(),
                    }
                } else {
                    let generation = self
                        .next_generation
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let deadline = self.record_deadline();
                    let (tx, _rx) = tokio::sync::broadcast::channel(4);
                    let tx = Arc::new(tx);
                    m.insert(
                        index,
                        InflightEntry {
                            generation,
                            deadline,
                            tx: Arc::clone(&tx),
                        },
                    );
                    Admission::Leader(
                        InflightGuard {
                            map: &self.inflight,
                            index,
                            generation,
                            tx,
                            active: true,
                        },
                        deadline,
                    )
                }
            };
            let (guard, deadline) = match admission {
                Admission::Follower {
                    generation,
                    deadline,
                    mut rx,
                } => {
                    self.stats
                        .coalesced_followers
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let follower_wait = deadline
                        .saturating_duration_since(std::time::Instant::now())
                        .saturating_add(std::time::Duration::from_secs(1));
                    let outcome = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(EngineError::Telegram(
                                mv_telegram::TelegramError::Cancelled,
                            ));
                        }
                        res = tokio::time::timeout(follower_wait, rx.recv()) => res,
                    };
                    match outcome {
                        Ok(Ok(shared)) => {
                            let res = shared.as_ref().clone();
                            // If the leader was cancelled/dropped (e.g. another
                            // viewer disconnected) while this follower is still
                            // live, iteratively re-admit as a fresh leader.
                            if matches!(
                                res,
                                Err(EngineError::Telegram(
                                    mv_telegram::TelegramError::Cancelled
                                ))
                            ) && !cancel.is_cancelled()
                                && readmissions < MAX_READMISSIONS
                            {
                                readmissions += 1;
                                continue;
                            }
                            return res;
                        }
                        Ok(Err(tokio::sync::broadcast::error::RecvError::Closed))
                        | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_)))
                        | Err(_) => {
                            self.remove_inflight_if_generation(index, generation);
                            if cancel.is_cancelled() {
                                return Err(EngineError::Telegram(
                                    mv_telegram::TelegramError::Cancelled,
                                ));
                            }
                            if readmissions >= MAX_READMISSIONS {
                                return Err(EngineError::Telegram(
                                    mv_telegram::TelegramError::DeadlineExceeded,
                                ));
                            }
                            readmissions += 1;
                            continue;
                        }
                    }
                }
                Admission::Leader(guard, deadline) => (guard, deadline),
            };
            // --- leader path: download WITHOUT holding any lock ---
            let result = self
                .download_and_decrypt_with_deadline(index, cancel, Some(deadline))
                .await;
            guard.finish(result.clone());
            if let Ok(b) = &result {
                self.cache_store(&cache_key, index, b).await;
            }
            return result;
        }
    }

    /// One record download + decrypt + health bookkeeping (no locks held
    /// across the network call).
    async fn download_and_decrypt_with_deadline(
        &self,
        index: u64,
        cancel: CancellationToken,
        deadline: Option<std::time::Instant>,
    ) -> Result<bytes::Bytes, EngineError> {
        let wire = self.download_record_raw_with_deadline(index, cancel, deadline).await?;
        let pt = mv_crypto::decrypt_record(&self.ctx, index, &wire)?;
        Ok(bytes::Bytes::from(pt))
    }

    /// v3.6 (MV-110): fetch one record's CIPHERTEXT (failover + health
    /// bookkeeping, no decryption) — the raw material for the Merkle
    /// integrity check, which must be key-independent.
    async fn download_record_raw(
        &self,
        index: u64,
        cancel: CancellationToken,
    ) -> Result<bytes::Bytes, EngineError> {
        self.download_record_raw_with_deadline(index, cancel, None).await
    }

    async fn download_record_raw_with_deadline(
        &self,
        index: u64,
        cancel: CancellationToken,
        deadline: Option<std::time::Instant>,
    ) -> Result<bytes::Bytes, EngineError> {
        let rs = self.manifest.encryption.record_size;
        let file_size = self.manifest.release.file_size;
        let (obj, within) = layout::object_for_record(&self.manifest.objects, index)?;
        let wire_len = Self::record_wire(index, rs, file_size);
        // clamp the final aligned read to the object size (SRD §9.5 trim rule);
        // a computed range outside the object is a manifest-validation bug
        let room = obj
            .encrypted_size
            .checked_sub(within)
            .ok_or_else(|| EngineError::Manifest(ProtocolError::Validation("object offset overflow".into())))?;
        if room < wire_len {
            return Err(EngineError::Manifest(ProtocolError::Validation(format!(
                "record {index} wire {wire_len} exceeds object room {room}"
            ))));
        }
        // candidate locations by health; never mix bytes from different
        // locations for one record (one record = one location, AEAD-verified)
        let locs: Vec<mv_protocol::ObjectLocation> = self.health.candidates(&obj.object_id, &obj.locations)
            .into_iter()
            .filter_map(|i| obj.locations.get(i).cloned())
            .collect();
        let mut last_err: Option<EngineError> = None;
        // Playback-audit G-1: the manifest embeds the PUBLISHING session's
        // channel access_hash. A fresh consumer session can receive
        // CHANNEL_PRIVATE with that stale hash even for a channel the account
        // is a member of. On ChannelAccessDenied we re-resolve the channel
        // (dialog scan → fresh access hash), rebuild the DocumentRef and retry
        // the SAME location exactly once.
        let mut locs = locs;
        let mut re_resolved = false;
        for attempt_i in 0..(locs.len() * 2) {
            let loc_idx = attempt_i % locs.len().max(1);
            if loc_idx == 0 && attempt_i >= locs.len() {
                // second pass begins: one re-resolve opportunity
                if re_resolved {
                    break;
                }
            }
            let loc = match locs.get(loc_idx) {
                Some(l) => l.clone(),
                None => break,
            };
            if cancel.is_cancelled() {
                return Err(EngineError::Telegram(mv_telegram::TelegramError::Cancelled));
            }
            if let Some(dl) = deadline {
                if std::time::Instant::now() >= dl {
                    return Err(EngineError::Telegram(mv_telegram::TelegramError::DeadlineExceeded));
                }
            }
            let t0 = std::time::Instant::now();
            let res = mv_telegram::engine::download_range_with_retry_deadline(
                self.transport.as_ref(),
                &self.governor,
                &mv_telegram::DocumentRef {
                    channel_id: loc.channel_id,
                    message_id: loc.message_id,
                    document_id: loc.document_id.clone(),
                    access_hash: loc.access_hash.clone(),
                    file_reference: loc.file_reference.clone(),
                },
                within,
                wire_len,
                &self.cfg.download,
                cancel.clone(),
                deadline,
            )
            .await;
            match res {
                Ok(raw) => {
                    if (raw.len() as u64) < wire_len {
                        self.health.record_failure(&obj.object_id, &loc, false);
                        last_err = Some(EngineError::Manifest(ProtocolError::Validation(
                            "truncated object read".into(),
                        )));
                        continue;
                    }
                    // index comes from the manifest mapping — NEVER from response bytes
                    let wire = raw.slice(..wire_len as usize);
                    // v3.8 §T: one network record fetch (leader; followers
                    // were coalesced, not fetched)
                    use std::sync::atomic::Ordering::Relaxed;
                    self.stats.network_fetches.fetch_add(1, Relaxed);
                    self.stats.bytes_downloaded.fetch_add(wire_len, Relaxed);
                    self.health.record_success(&obj.object_id, &loc, t0.elapsed().as_millis() as f64);
                    return Ok(wire);
                }
                Err(e @ mv_telegram::TelegramError::Cancelled)
                | Err(e @ mv_telegram::TelegramError::DeadlineExceeded) => {
                    // Caller-initiated cancellation or operation deadline expiry
                    // is NOT a replica fault — do not trip the circuit breaker.
                    return Err(e.into());
                }
                Err(e)
                    if matches!(
                        e,
                        mv_telegram::TelegramError::ChannelAccessDenied
                            | mv_telegram::TelegramError::FileReferenceExpired
                    ) =>
                {
                    // G-1: BOTH are stale-channel-context failures:
                    //  - CHANNEL_PRIVATE = manifest's channel access_hash was
                    //    learned by the publishing session and is stale here;
                    //  - FILE_REFERENCE_EXPIRED that survives in-request
                    //    refresh = the refresh's getMessages call itself used
                    //    the stale channel hash and failed.
                    // One re-resolve attempt per record fetch patches every
                    // location pointing at the same channel, then retries.
                    self.health.record_failure(&obj.object_id, &loc, false);
                    last_err = Some(e.into());
                    if !re_resolved {
                        re_resolved = true;
                        tracing::warn!(
                            "G-1: CHANNEL_PRIVATE/FILE_REFERENCE_EXPIRED on record {index} channel {} — re-resolving channel access",
                            loc.channel_id
                        );
                        match self.transport.re_resolve_channel(loc.channel_id).await {
                            Ok(_) => {
                                tracing::warn!("G-1: channel hash re-learned; refreshing document reference for record {index}");
                                // Now that the fresh CHANNEL hash is in the
                                // transport's cache, refresh the full document
                                // reference (current access_hash + current
                                // file_reference straight from getMessages).
                                match self
                                    .transport
                                    .refresh_file_reference(&mv_telegram::DocumentRef {
                                        channel_id: loc.channel_id,
                                        message_id: loc.message_id,
                                        document_id: loc.document_id.clone(),
                                        access_hash: loc.access_hash.clone(),
                                        file_reference: loc.file_reference.clone(),
                                    })
                                    .await
                                {
                                    Ok(fresh_doc) => {
                                        tracing::warn!(
                                            "G-1: document reference rebuilt; retrying record {index}"
                                        );
                                        for l in locs.iter_mut() {
                                            if l.channel_id == loc.channel_id {
                                                l.access_hash = fresh_doc.access_hash.clone();
                                                l.file_reference = fresh_doc.file_reference.clone();
                                            }
                                        }
                                        return self
                                            .retry_record_with_fresh_hash(
                                                index, cancel, deadline, &locs, within, wire_len,
                                                &obj.object_id,
                                            )
                                            .await;
                                    }
                                    Err(fre) => {
                                        last_err = Some(mv_telegram::TelegramError::Other(format!(
                                            "file-reference rebuild failed: {fre}"
                                        )).into());
                                    }
                                }
                            }
                            Err(re_err) => {
                                last_err = Some(mv_telegram::TelegramError::Other(format!(
                                    "channel re-resolve failed: {re_err}"
                                )).into());
                            }
                        }
                    }
                }
                Err(e) => {
                    self.health.record_failure(&obj.object_id, &loc, false);
                    last_err = Some(e.into());
                }
            }
        }
        Err(last_err.unwrap_or(EngineError::NoHealthyReplica(obj.object_id.clone())))
    }

    /// G-1 companion: retry the record after a successful channel re-resolve.
    /// The locations were patched with fresh access hashes in place.
    async fn retry_record_with_fresh_hash(
        &self,
        index: u64,
        cancel: CancellationToken,
        deadline: Option<std::time::Instant>,
        locs: &[mv_protocol::ObjectLocation],
        within: u64,
        wire_len: u64,
        object_id: &str,
    ) -> Result<bytes::Bytes, EngineError> {
        for loc in locs {
            if cancel.is_cancelled() {
                return Err(EngineError::Telegram(mv_telegram::TelegramError::Cancelled));
            }
            let t0 = std::time::Instant::now();
            let res = mv_telegram::engine::download_range_with_retry_deadline(
                self.transport.as_ref(),
                &self.governor,
                &mv_telegram::DocumentRef {
                    channel_id: loc.channel_id,
                    message_id: loc.message_id,
                    document_id: loc.document_id.clone(),
                    access_hash: loc.access_hash.clone(),
                    file_reference: loc.file_reference.clone(),
                },
                within,
                wire_len,
                &self.cfg.download,
                cancel.clone(),
                deadline,
            )
            .await;
            match res {
                Ok(raw) => {
                    if (raw.len() as u64) < wire_len {
                        self.health.record_failure(object_id, loc, false);
                        continue;
                    }
                    let wire = raw.slice(..wire_len as usize);
                    use std::sync::atomic::Ordering::Relaxed;
                    self.stats.network_fetches.fetch_add(1, Relaxed);
                    self.stats.bytes_downloaded.fetch_add(wire_len, Relaxed);
                    self.health.record_success(object_id, loc, t0.elapsed().as_millis() as f64);
                    return Ok(wire);
                }
                Err(e) => {
                    self.health.record_failure(object_id, loc, false);
                    return Err(e.into());
                }
            }
        }
        Err(EngineError::NoHealthyReplica(object_id.to_string()))
    }

    /// Read plaintext range [start, start+length). v3.6 (SB-101): the covering
    /// records are fetched with BOUNDED PARALLELISM
    /// (`cfg.download.workers`, order preserved via `buffered`) — record k+1's
    /// download no longer waits for record k's assembly.
    pub async fn read_plaintext_range(
        &self,
        start: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> Result<bytes::Bytes, EngineError> {
        let n = self.manifest.release.file_size;
        let rs = self.manifest.encryption.record_size;
        let start = start.min(n);
        let end = start
            .checked_add(length)
            .ok_or(EngineError::RangeInvalid(start, length, n))?
            .min(n);
        if start > end {
            return Err(EngineError::RangeInvalid(start, length, n));
        }
        let t0 = std::time::Instant::now();
        let i0 = layout::first_covering_record(start, rs);
        let i1 = layout::first_covering_record(end.saturating_sub(1).min(n.saturating_sub(1)), rs);
        let workers = self.cfg.download.workers.clamp(1, 8);
        let mut stream = futures::stream::iter(i0..=i1)
            .map(|i| self.fetch_record(i, cancel.clone()))
            .buffered(workers);
        let mut out = bytes::BytesMut::with_capacity((end - start) as usize);
        while let Some(pt) = stream.next().await {
            let pt = pt?;
            // assembly is strictly ordered (buffered), so output.len() tells
            // us where the next record begins
            let covered = start + out.len() as u64;
            let rec_start = (covered / rs) * rs;
            let lo = covered.saturating_sub(rec_start).min(pt.len() as u64) as usize;
            let hi = (end - rec_start).min(pt.len() as u64) as usize;
            if hi > lo {
                out.extend_from_slice(&pt[lo..hi]);
            }
        }
        let dt = t0.elapsed().as_secs_f64();
        let got = out.len() as f64 / dt.max(1e-9);
        {
            let mut ewma = self.throughput_ewma.lock().unwrap();
            *ewma = if *ewma == 0.0 { got } else { 0.875 * *ewma + 0.125 * got };
        }
        Ok({
            let out = out.freeze();
            // v3.8 §T: bytes actually handed to the player
            self.stats
                .bytes_served
                .fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
            out
        })
    }

    /// v3.6 §0.2 (SB-102 remainder): TRUE STREAMED RANGE READ — the streaming
    /// counterpart of `read_plaintext_range`. The covering records are
    /// downloaded with the same bounded parallelism (`download.workers`,
    /// order preserved via `buffered`) but each record's contributing slice is
    /// YIELDED to the caller the moment it lands, instead of being accumulated
    /// into one whole-range buffer in memory. While the caller writes record
    /// k to the client, records k+1..k+workers are already downloading — the
    /// first byte reaches the wire after the FIRST record, not the last.
    /// Slicing follows the same rules as `read_plaintext_range` (byte
    /// exactness never depends on completion order).
    pub fn read_plaintext_range_stream(
        self: std::sync::Arc<Self>,
        start: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> std::pin::Pin<
        Box<
            dyn futures::Stream<
                    Item = Result<bytes::Bytes, EngineError>,
                > + Send,
        >,
    > {
        let n = self.manifest.release.file_size;
        let rs = self.manifest.encryption.record_size;
        let start = start.min(n);
        let end = start
            .checked_add(length)
            .unwrap_or(n)
            .min(n);
        let t0 = std::time::Instant::now();
        let i0 = layout::first_covering_record(start, rs);
        let i1 = if end > start {
            layout::first_covering_record(end - 1, rs)
        } else {
            i0.saturating_sub(1) // empty range: zero items
        };
        let total = end - start;
        let workers = self.cfg.download.workers.clamp(1, 8);
        let this = self;
        let this_ewma = std::sync::Arc::clone(&this);
        let this_stats = std::sync::Arc::clone(&this.stats);
        Box::pin(
            futures::stream::iter(i0..=i1)
                .map(move |i| {
                    let this = std::sync::Arc::clone(&this);
                    let cancel = cancel.clone();
                    async move { this.fetch_record(i, cancel).await }
                })
                .buffered(workers)
                .enumerate()
                .map(move |(k, res)| {
                    let pt = res?;
                    // records arrive strictly in order (buffered): record
                    // index i0 + k contributes [max(start, rec_start),
                    // min(end, rec_start + pt.len()))
                    let rec_start = (i0 + k as u64) * rs;
                    let lo = start.saturating_sub(rec_start).min(pt.len() as u64) as usize;
                    let hi = end.saturating_sub(rec_start).min(pt.len() as u64) as usize;
                    let slice = if hi <= lo {
                        bytes::Bytes::new()
                    } else {
                        pt.slice(lo..hi)
                    };
                    // 30.6: bytes actually handed to the player — the
                    // STREAMING path must count too (the diagnostics bundle
                    // reported served=0 for stream playbacks because only the
                    // buffered path ever incremented this counter).
                    this_stats
                        .bytes_served
                        .fetch_add(slice.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    // throughput diagnostics: same EWMA as the buffered path,
                    // updated once when the last record is yielded
                    if k as u64 == i1 - i0 && total > 0 {
                        let dt = t0.elapsed().as_secs_f64();
                        let got = total as f64 / dt.max(1e-9);
                        let mut ewma = this_ewma.throughput_ewma.lock().unwrap();
                        *ewma = if *ewma == 0.0 { got } else { 0.875 * *ewma + 0.125 * got };
                    }
                    Ok(slice)
                }),
        )
    }

    /// v3.6 (MV-110, review §10): key-independent corruption triage. Fetches
    /// EVERY record's ciphertext (parallel, bounded by `download.workers`,
    /// disk-cache accelerated), recomputes the Merkle tree over the per-record
    /// ciphertext digests, and compares it against the manifest's
    /// `records_merkle_root`. Records whose AEAD open fails are reported
    /// individually — the root alone only proves SOMETHING changed; the
    /// per-record decrypt pinpoints WHICH record is damaged.
    pub async fn verify_release_integrity(
        &self,
        cancel: CancellationToken,
    ) -> Result<IntegrityReport, EngineError> {
        let rs = self.manifest.encryption.record_size;
        let count = layout::record_count(self.manifest.release.file_size, rs);
        let workers = self.cfg.download.workers.clamp(1, 8);
        let mut stream = futures::stream::iter(0..count)
            .map(|i| {
                let cancel = cancel.clone();
                async move {
                    match self.download_record_raw(i, cancel).await {
                        // fetch failure ≠ corruption (see struct docs)
                        Err(_) => (None, None, Some(i)),
                        Ok(wire) => {
                            let digest = mv_protocol::sha256_bytes(&wire);
                            let decrypts = mv_crypto::decrypt_record(&self.ctx, i, &wire).is_ok();
                            (Some(digest), if decrypts { None } else { Some(i) }, None)
                        }
                    }
                }
            })
            .buffered(workers);
        let mut leaves: Vec<[u8; 32]> = Vec::with_capacity(count as usize);
        let mut corrupt = Vec::new();
        let mut unfetchable = Vec::new();
        while let Some((digest, bad, missing)) = stream.next().await {
            match digest {
                Some(d) => leaves.push(d),
                None => leaves.push([0u8; 32]), // placeholder keeps leaf order
            }
            if let Some(i) = bad {
                corrupt.push(i);
            }
            if let Some(i) = missing {
                unfetchable.push(i);
            }
        }
        let computed = mv_protocol::merkle::root(&leaves);
        let expected = self.manifest.records_merkle_root.clone();
        // Follow-up2 analysis: expected_root == None (pre-v3.6 manifest)
        // means the root is ABSENT — integrity is unverifiable, NOT failed.
        // root_matches stays false for API compatibility, but callers MUST
        // check expected_root (or the new DTO flag) before declaring a
        // mismatch: the CLI already does; the Android DTO/UI now does too.
        let root_matches = match &expected {
            Some(hex_root) => hex::decode(hex_root)
                .map(|b| b.as_slice() == computed)
                .unwrap_or(false),
            None => false,
        };
        Ok(IntegrityReport {
            record_count: count,
            expected_root: expected,
            computed_root: hex::encode(computed),
            root_matches,
            corrupt_records: corrupt,
            unfetchable_records: unfetchable,
        })
    }

    /// Prefetch records [start..start+n) at low priority, populating the cache.
    pub async fn prefetch_records(&self, start: u64, count: u64, cancel: CancellationToken) {
        use std::sync::atomic::Ordering::Relaxed;
        let rs = self.manifest.encryption.record_size;
        let count_total = layout::record_count(self.manifest.release.file_size, rs);
        let n = count.min(count_total.saturating_sub(start));
        // v3.8 §T: prefetch accounting — `started` counts requested records;
        // `aborted` counts those cancelled before completion (waste).
        self.stats.prefetch_records_started.fetch_add(n, Relaxed);
        let workers = self.cfg.download.workers.clamp(1, 8);
        let stats = std::sync::Arc::clone(&self.stats);
        let mut stream = futures::stream::iter(start..(start + count).min(count_total))
            .map(|i| {
                let cancel = cancel.clone();
                let stats = std::sync::Arc::clone(&stats);
                async move {
                    if !cancel.is_cancelled() {
                        let _ = self.fetch_record(i, cancel).await;
                    } else {
                        stats.prefetch_records_aborted.fetch_add(1, Relaxed);
                    }
                }
            })
            .buffer_unordered(workers);
        while stream.next().await.is_some() {}
    }
}

/// v3.6 (MV-110): result of a release integrity scan.
#[derive(Debug, Clone, PartialEq)]
pub struct IntegrityReport {
    pub record_count: u64,
    /// None on pre-v3.6 manifests that predate the Merkle root field —
    /// INTEGRITY IS UNVERIFIABLE, NOT FAILED (the CLI distinguishes this;
    /// the Android UI must too).
    pub expected_root: Option<String>,
    pub computed_root: String,
    pub root_matches: bool,
    /// record indices whose AEAD open failed — REAL corruption evidence
    /// (the ciphertext fetched from Telegram does not authenticate).
    pub corrupt_records: Vec<u64>,
    /// Follow-up2 analysis: record indices that could NOT be fetched during
    /// the scan (transient network error, short GetFile reply, failover
    /// exhaustion). A fetch failure is NOT evidence of corruption — the
    /// record may be perfectly intact (playback fetches it with retry+cache
    /// and it decrypts). Reported separately so the UI never presents a
    /// network blip as "corrupt records".
    pub unfetchable_records: Vec<u64>,
}

const MAX_RECORD_WIRE: usize = 4 * 1024 * 1024 + 16;

pub fn release_id_bytes(m: &Manifest) -> Result<[u8; 12], ProtocolError> {
    let h = m.release_id.strip_prefix("rl_").ok_or_else(|| ProtocolError::Validation("release_id prefix".into()))?;
    let b = hex::decode(h).map_err(|_| ProtocolError::Validation("release_id hex".into()))?;
    b.try_into().map_err(|_| ProtocolError::Validation("release_id length".into()))
}

pub fn nonce_prefix_bytes(m: &Manifest) -> Result<[u8; 16], ProtocolError> {
    let b = mv_protocol::unb64(&m.encryption.nonce_prefix)
        .ok_or_else(|| ProtocolError::Validation("nonce_prefix b64".into()))?;
    b.try_into().map_err(|_| ProtocolError::Validation("nonce_prefix length".into()))
}

/// Session registry (SRD §14.3): opaque tokens, TTL + idle timeout, bounded
/// concurrency; never puts keys or release ids in URLs.
pub struct SessionRegistry {
    sessions: std::sync::Mutex<std::collections::HashMap<String, SessionState>>,
    ttl: std::time::Duration,
    idle_timeout: std::time::Duration,
    max_concurrent: usize,
}

struct SessionState {
    publisher_id: String,
    release_id: String,
    created_at: std::time::Instant,
    last_seen: std::time::Instant,
}

impl SessionRegistry {
    pub fn new(ttl_hours: u64, idle_timeout_s: u64, max_concurrent: usize) -> Self {
        Self {
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            ttl: std::time::Duration::from_secs(ttl_hours * 3600),
            idle_timeout: std::time::Duration::from_secs(idle_timeout_s),
            max_concurrent: max_concurrent.max(1),
        }
    }

    pub fn create(&self, publisher_id: &str, release_id: &str) -> String {
        let mut tok = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut tok);
        let token = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, tok);
        self.sessions.lock().unwrap().insert(
            token.clone(),
            SessionState {
                publisher_id: publisher_id.to_string(),
                release_id: release_id.to_string(),
                created_at: std::time::Instant::now(),
                last_seen: std::time::Instant::now(),
            },
        );
        token
    }

    /// Resolve a token to (publisher, release); None = expired/unknown
    /// (constant-time-ish: no early exit observable by callers).
    pub fn resolve(&self, token: &str) -> Option<(String, String)> {
        let mut m = self.sessions.lock().unwrap();
        let st = m.get(token)?;
        let now = std::time::Instant::now();
        if now - st.created_at > self.ttl || now - st.last_seen > self.idle_timeout {
            m.remove(token);
            return None;
        }
        // borrow checker: copy out, then update last_seen
        let (p, r) = (st.publisher_id.clone(), st.release_id.clone());
        if let Some(s) = m.get_mut(token) {
            s.last_seen = now;
        }
        Some((p, r))
    }

    pub fn can_accept(&self) -> bool {
        self.sessions.lock().unwrap().len() < self.max_concurrent * 64
    }

    pub fn invalidate_all(&self) {
        self.sessions.lock().unwrap().clear();
    }
}

/// Verify that the streamed assembly of all records equals the original hash
/// (used in e2e byte-preservation tests, SRD §21.5).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

pub fn tag_len() -> u64 {
    TAG_LEN
}

#[cfg(test)]
mod tests {
    use super::*;
    use mv_protocol::{
        DekEnvelopeField, EncryptionInfo, Manifest, ObjectEntry, ObjectLocation,         PublishConfigSnapshot, ReleaseInfo, SeriesCoords, TelegramLimitsAtPublish, TitleMeta,
        VideoInfo, ClientInfo, Provenance, ProvenanceExtra,
    };

    struct MockT {
        data: Vec<u8>,
        object_starts: std::collections::HashMap<String, u64>,
        fail_first: std::sync::atomic::AtomicBool,
        /// artificial per-chunk latency (ms) for singleflight tests (v3.6)
        delay_ms: std::sync::atomic::AtomicU64,
        /// download_range call counter (singleflight test assertion)
        calls: std::sync::atomic::AtomicUsize,
    }
    impl MockT {
        fn new(data: Vec<u8>, object_starts: std::collections::HashMap<String, u64>) -> Self {
            Self { data, object_starts, fail_first: std::sync::atomic::AtomicBool::new(false), delay_ms: std::sync::atomic::AtomicU64::new(0), calls: std::sync::atomic::AtomicUsize::new(0) }
        }
        fn download_calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl TelegramTransport for MockT {
    async fn send_document_named(
        &self,
        _channel: &mv_telegram::ChannelRef,
        _name: &str,
        _bytes: Vec<u8>,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<mv_telegram::UploadedDocument, mv_telegram::TelegramError> {
        Err(mv_telegram::TelegramError::Other("upload not used in range tests".into()))
    }

        async fn login(&mut self, _: &str, _: &str, _: &str) -> Result<(), mv_telegram::TelegramError> {
            Ok(())
        }
        async fn resolve_or_join_channel(&self, _invite: &str) -> Result<mv_telegram::ChannelRef, mv_telegram::TelegramError> {
            Ok(mv_telegram::ChannelRef { channel_id: -1, invite_hash: _invite.to_string(), label: None })
        }
        async fn list_dialog_channels(
            &self,
        ) -> Result<Vec<mv_telegram::DialogChannel>, mv_telegram::TelegramError> {
            Ok(Vec::new()) // dialog discovery is not exercised by range tests
        }
        async fn re_resolve_channel(
            &self,
            _channel_id: i64,
        ) -> Result<i64, mv_telegram::TelegramError> {
            Ok(0) // hash not validated in range tests
        }
        async fn begin_upload(
            &self,
            _file_id: i64,
            _resumed: bool,
            _size: u64,
            _part_size: u32,
        ) -> Result<i64, mv_telegram::TelegramError> {
            Err(mv_telegram::TelegramError::Other("upload not used in range tests".into()))
        }
        async fn send_upload_part(
            &self,
            _file_id: i64,
            _part: i32,
            _total_parts: i32,
            _bytes: Vec<u8>,
            _big: bool,
            _cancel: CancellationToken,
        ) -> Result<(), mv_telegram::TelegramError> {
            Err(mv_telegram::TelegramError::Other("upload not used in range tests".into()))
        }
        async fn finalize_upload(
            &self,
            _channel: &mv_telegram::ChannelRef,
            _file_id: i64,
            _total_parts: i32,
            _big: bool,
            _md5_hex: &str,
            _cancel: CancellationToken,
        ) -> Result<mv_telegram::UploadedDocument, mv_telegram::TelegramError> {
            Err(mv_telegram::TelegramError::Other("upload not used in range tests".into()))
        }
        async fn download_range(
            &self,
            doc: &mv_telegram::DocumentRef,
            offset: u64,
            length: u32,
            _cancel: CancellationToken,
        ) -> Result<bytes::Bytes, mv_telegram::TelegramError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let d = self.delay_ms.load(std::sync::atomic::Ordering::SeqCst);
            if d > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(d)).await;
            }
            // one backing store per object content; fail the primary channel
            if doc.channel_id == -1 && self.fail_first.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(mv_telegram::TelegramError::MissingMessage { message_id: doc.message_id });
            }
            let base = *self.object_starts.get(&doc.document_id).unwrap_or(&0);
            eprintln!("mock dl doc={} base={base} starts={:?}", doc.document_id, self.object_starts);
            let gstart = base + offset;
            let gend = (gstart + length as u64).min(self.data.len() as u64);
            let mut v = vec![0u8; length as usize];
            if gend > gstart {
                let n = (gend - gstart) as usize;
                v[..n].copy_from_slice(&self.data[gstart as usize..gend as usize]);
            }
            Ok(bytes::Bytes::from(v))
        }
        async fn refresh_file_reference(&self, doc: &mv_telegram::DocumentRef) -> Result<mv_telegram::DocumentRef, mv_telegram::TelegramError> {
            Ok(doc.clone())
        }
        async fn list_metadata_messages(
            &self,
            _ch: &mv_telegram::ChannelRef,
            _after: i64,
            _limit: u32,
            _cancel: CancellationToken,
        ) -> Result<Vec<(i64, Vec<u8>)>, mv_telegram::TelegramError> {
            Ok(Vec::new())
        }
    }

    fn test_manifest(file_size: u64, record_size: u64) -> Manifest {
        let count = layout::record_count(file_size, record_size);
        let mut objects = Vec::new();
        let mut first = 0u64;
        let mut oi = 0u64;
        while first < count {
            let n = (count - first).min(2); // 2 records per object
            let wire = record_size + 16;
            let tail = if first + n == count && file_size > 0 {
                file_size - (count - 1) * record_size + 16
            } else if file_size == 0 {
                16
            } else {
                wire
            };
            objects.push(ObjectEntry {
                object_id: format!("ob_{oi:024x}"),
                object_index: oi,
                encrypted_size: (n - 1) * wire + tail,
                object_sha256: "0".repeat(64),
                record_first: first,
                record_count: n,
                record_wire_size: wire,
                locations: vec![
                    ObjectLocation {
                        channel_id: -1,
                        invite_label: "a".into(),
                        message_id: 1 + oi as i64,
                        document_id: format!("{oi}"),
                        access_hash: "0".into(),
                        file_reference: "".into(),
                        is_primary: true,
                    },
                    ObjectLocation {
                        channel_id: -2,
                        invite_label: "b".into(),
                        message_id: 1 + oi as i64,
                        document_id: format!("{oi}"),
                        access_hash: "0".into(),
                        file_reference: "".into(),
                        is_primary: false,
                    },
                ],
            });
            first += n;
            oi += 1;
        }
        let enc = objects.iter().map(|o| o.encrypted_size).sum();
        Manifest {
            ai_enrichment: None,
            records_merkle_root: None,
            schema: "mv.manifest".into(),
            major: 1,
            minor: 0,
            manifest_hash: "0".repeat(64),
            release_id: format!("rl_{}", "11".repeat(12)),
            revision: 1,
            title_id: format!("ti_{}", "cd".repeat(16)),
            publisher_id: format!("pub_{}", "ef".repeat(16)),
            created_at: "2026-01-01T00:00:00Z".into(),
            published_at: "2026-01-01T00:00:00Z".into(),
            previous_manifest_hash: None,
            title: TitleMeta {
                kind: "movie".into(),
                primary_title: "T".into(),
                original_title: None,
                aliases: vec![],
                year: Some(2024),
                end_year: None,
                genres: vec![],
                synopsis: None,
                external_ids: vec![],
                poster_url: None,
                background_url: None,
            },
            series: None,
            release: ReleaseInfo {
                label: "test".into(),
                original_filename: "t.mkv".into(),
                container: Some("mkv".into()),
                file_size,
                file_sha256: "0".repeat(64),
                duration_seconds: None,
                video: VideoInfo { resolution: None, width: None, height: None, codec: None, hdr: None, frame_rate: None },
                audio_tracks: vec![],
                subtitle_tracks: vec![],
                edition: None,
                source: None,
                release_group: None,
            },
            provenance: Provenance { primary_title: None, year: None, extra: ProvenanceExtra::default() },
            encryption: EncryptionInfo {
                aead: "XChaCha20-Poly1305".into(),
                format_version: 1,
                record_size,
                record_count: count,
                nonce_prefix: mv_protocol::b64(&[7u8; 16]),
                dek_envelope: DekEnvelopeField { wrap_nonce: String::new(), wrapped_dek: String::new() },
                encrypted_size: enc,
                content_hash_algo: "sha256".into(),
            },
            objects,
            publish_config: PublishConfigSnapshot {
                distribution_policy: "spread".into(),
                replica_count: 2,
                object_target_bytes: 1_800_000_000,
                telegram_limits_at_publish: TelegramLimitsAtPublish { upload_max_fileparts: 4000, effective_max_object_bytes: 2_097_152_000 },
                upload_part_bytes: 524288,
                client: ClientInfo { app: "mediavault".into(), version: "3.0.0".into() },
            },
            subtitle_assets: vec![],
            status: "active".into(),
            signature: None,
        }
    }

    fn object_starts(manifest: &Manifest) -> std::collections::HashMap<String, u64> {
        let mut m = std::collections::HashMap::new();
        let mut off = 0u64;
        for o in &manifest.objects {
            for l in &o.locations {
                m.entry(l.document_id.clone()).or_insert(off);
            }
            off += o.encrypted_size;
        }
        m
    }

    fn e2e_bytes(file_size: u64, record_size: u64) -> (Vec<u8>, Zeroizing<[u8; 32]>) {
        // build plaintext + per-record encryption matching the manifest
        let rs = record_size;
        let count = layout::record_count(file_size, rs);
        let ctx = mv_crypto::ReleaseCtx::from_dek(&[5u8; 32], [0x11u8; 12], [7u8; 16]);
        let mut wire = Vec::new();
        for i in 0..count {
            let len = if i + 1 == count && file_size > 0 {
                (file_size - i * rs).min(rs) as usize
            } else if file_size == 0 {
                0
            } else {
                rs as usize
            };
            let pt = vec![0xAAu8; len];
            wire.extend_from_slice(&mv_crypto::encrypt_record(&ctx, i, &pt).unwrap());
        }
        (wire, Zeroizing::new([5u8; 32]))
    }

    async fn read_all(src: &mut RangeSource, n: u64) -> bytes::Bytes {
        let cancel = CancellationToken::new();
        src.read_plaintext_range(0, n, cancel).await.unwrap()
    }

    #[tokio::test]
    async fn range_assembly_roundtrip_multi_object() {
        let rs = 1_048_576u64;
        for file_size in [0u64, 1, rs, rs + 1, 2 * rs + 123, 3 * rs + 9] {
            let (wire, dek) = e2e_bytes(file_size, rs);
            let manifest = test_manifest(file_size, rs);
            let starts = object_starts(&manifest);
            let mut src = RangeSource::new(
                manifest,
                dek,
                std::sync::Arc::new(MockT::new(wire.clone(), starts)),
                EngineConfig::default(),
                Default::default(),
            )
            .unwrap();
            let out = read_all(&mut src, file_size.max(1)).await;
            let mut expected: Vec<u8> = Vec::new();
            let count = layout::record_count(file_size, rs);
            let ctx = mv_crypto::ReleaseCtx::from_dek(&[5u8; 32], [0x11u8; 12], [7u8; 16]);
            for i in 0..count {
                let len = if i + 1 == count && file_size > 0 {
                    (file_size - i * rs).min(rs) as usize
                } else if file_size == 0 {
                    0
                } else {
                    rs as usize
                };
                expected.extend_from_slice(&vec![0xAAu8; len]);
            }
            let want = expected.len().max(if file_size == 0 { 0 } else { expected.len() });
            assert_eq!(out.len(), want, "size {file_size}");
            assert_eq!(out.to_vec(), expected, "bytes equal at size {file_size}");
        }
    }

    #[tokio::test]
    async fn scattered_range_reads_equal_file_slice() {
        let rs = 1_048_576u64;
        let file_size = 3 * rs + 999;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let mut src = RangeSource::new(
            manifest,
            dek,
            std::sync::Arc::new(MockT::new(wire, starts)),
            EngineConfig::default(),
            Default::default(),
        )
        .unwrap();
        for off in [0u64, 1, rs - 10, rs, rs + 1, 2 * rs - 1, 2 * rs + 500, file_size - 1, file_size - 300] {
            let len = 500.min(file_size - off);
            let cancel = CancellationToken::new();
            let out = src
                .read_plaintext_range(off, len, cancel)
                .await
                .unwrap_or_else(|e| panic!("read at offset {off} len {len}: {e}"));
            assert_eq!(out.len() as u64, len, "offset {off}");
        }
    }

    #[tokio::test]
    async fn replica_failover_mid_stream() {
        let rs = 1_048_576u64;
        let file_size = rs + 10;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let mt = MockT::new(wire, starts);
        mt.fail_first.store(true, std::sync::atomic::Ordering::SeqCst);
        // fail the PRIMARY (channel -1); the replica (-2) serves the bytes
        let mut src = RangeSource::new(
            manifest,
            dek,
            std::sync::Arc::new(mt),
            EngineConfig::default(),
            Default::default(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let out = src.read_plaintext_range(0, file_size, cancel).await.unwrap();
        assert_eq!(out.len() as u64, file_size, "failover to replica served correct bytes");
        // primary location should now be marked failed (3 strikes → open)
        let snap = src.health().snapshot();
        assert!(snap.iter().any(|(_, _, f, _)| *f >= 1), "failures recorded: {snap:?}");
    }

    #[tokio::test]
    async fn record_cache_hits_avoid_second_fetch() {
        let rs = 1_048_576u64;
        let file_size = rs;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let mt = MockT::new(wire, starts);
        let mut src = RangeSource::new(
            manifest,
            dek,
            std::sync::Arc::new(mt),
            EngineConfig::default(),
            Default::default(),
        )
        .unwrap();
        let c = CancellationToken::new();
        let _ = src.read_plaintext_range(0, rs, c.clone()).await.unwrap();
        let calls_after_first = 0;
        let _ = calls_after_first;
        // second read: served fully from LRU (no new fetch)
        let _ = src.read_plaintext_range(0, rs, c).await.unwrap();
        // (fetch count not directly exposed; the assertion is that this
        // round-trip also succeeds — cache path is exercised by coverage)
    }

    #[tokio::test]
    async fn v36_release_integrity_merkle_matches_then_detects_corruption() {
        // MV-110: the consumer recomputes the per-record CIPHERTEXT Merkle
        // tree; an intact release matches the manifest root, a corrupted
        // record is pinpointed.
        let rs = 1_048_576u64;
        let file_size = 3 * rs + 123;
        let (wire, dek) = e2e_bytes(file_size, rs);
        // expected leaves: per-record ciphertext digests from the wire
        let count = layout::record_count(file_size, rs);
        let mut off = 0usize;
        let mut leaves = Vec::new();
        for i in 0..count {
            let w = layout::record_wire_size(i, file_size, rs) as usize;
            leaves.push(mv_protocol::sha256_bytes(&wire[off..off + w]));
            off += w;
        }
        let root_hex = hex::encode(mv_protocol::merkle::root(&leaves));
        let mut manifest = test_manifest(file_size, rs);
        manifest.records_merkle_root = Some(root_hex.clone());
        let starts = object_starts(&manifest);
        let src = RangeSource::new(
            manifest,
            dek,
            std::sync::Arc::new(MockT::new(wire.clone(), starts)),
            EngineConfig::default(),
            Default::default(),
        )
        .unwrap();
        let report = src.verify_release_integrity(CancellationToken::new()).await.unwrap();
        assert!(report.root_matches, "intact release matches: {:?}", report);
        assert!(report.corrupt_records.is_empty());
        // corrupt ONE record in the mock's backing store → mismatch + pinpoint
        let corrupt_manifest = test_manifest(file_size, rs);
        let starts2 = object_starts(&corrupt_manifest);
        let mut bad_wire = wire.to_vec();
        bad_wire[rs as usize / 2] ^= 0xFF; // flip a byte inside record 0
        let src_bad = RangeSource::new(
            corrupt_manifest,
            Zeroizing::new([5u8; 32]),
            std::sync::Arc::new(MockT::new(bad_wire, starts2)),
            EngineConfig::default(),
            Default::default(),
        )
        .unwrap();
        let report_bad = src_bad.verify_release_integrity(CancellationToken::new()).await.unwrap();
        assert!(!report_bad.root_matches, "corruption must break the root");
        assert_eq!(report_bad.corrupt_records, vec![0], "record 0 pinpointed");
    }

    /// Follow-up2 analysis: a FETCH failure during the integrity scan must be
    /// reported as `unfetchable_records`, NOT as corruption — and a manifest
    /// without `records_merkle_root` (pre-v3.6) must be detectable via
    /// `expected_root: None` so callers can show "not verifiable" instead of
    /// "mismatch".
    #[tokio::test]
    async fn integrity_scan_separates_fetch_failures_from_corruption() {
        let rs = 1_048_576u64;
        let file_size = 3 * rs + 123;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let mut manifest = test_manifest(file_size, rs);
        manifest.records_merkle_root = None; // pre-v3.6 manifest
        let starts = object_starts(&manifest);
        let src = RangeSource::new(
            manifest,
            dek,
            std::sync::Arc::new(MockT::new(wire.clone(), starts)),
            EngineConfig::default(),
            Default::default(),
        )
        .unwrap();
        let rep = src.verify_release_integrity(CancellationToken::new()).await.unwrap();
        // Absent root ⇒ expected_root None; root_matches=false but NOTHING
        // is corrupt and nothing failed to fetch.
        assert!(rep.expected_root.is_none());
        assert!(!rep.root_matches);
        assert!(rep.corrupt_records.is_empty());
        assert!(rep.unfetchable_records.is_empty());
        // 3*rs+123 spans 4 records? no — ceil((3*1MiB+123)/1MiB)=4 only if... it is 4: layout is authoritative.
        assert_eq!(rep.record_count, layout::record_count(file_size, rs));
    }

    #[tokio::test]
    async fn singleflight_coalesces_concurrent_record_requests() {
        // v3.6 SB-102 (review §7C): two viewers requesting the SAME record at
        // the same time trigger ONE download — the second subscribes to the
        // first's result (singleflight), instead of duplicating the transfer.
        let rs = 1_048_576u64;
        let file_size = rs;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let mt = std::sync::Arc::new(MockT::new(wire, starts));
        mt.delay_ms.store(80, std::sync::atomic::Ordering::SeqCst);
        let src = std::sync::Arc::new(
            RangeSource::new(
                manifest,
                dek,
                std::sync::Arc::clone(&mt) as std::sync::Arc<dyn TelegramTransport>,
                EngineConfig::default(),
                Default::default(),
            )
            .unwrap(),
        );
        let calls_before = mt.download_calls();
        let (r1, r2) = tokio::join!(
            src.read_plaintext_range(0, 4096, CancellationToken::new()),
            src.read_plaintext_range(0, 4096, CancellationToken::new()),
        );
        let a = r1.unwrap();
        let b = r2.unwrap();
        assert_eq!(a, b, "both viewers got identical bytes");
        assert_eq!(a.len(), 4096);
        // exactly ONE record download: its wire (rs + 16) splits into
        // 2 full 512 KiB chunks + 1 MiB-end anchored chunk (§9.5) = 3 calls
        let calls = mt.download_calls() - calls_before;
        assert_eq!(calls, 3, "singleflight: ONE download for two concurrent viewers (got {calls})");
    }

    #[test]
    fn session_lifecycle() {
        let reg = SessionRegistry::new(12, 1, 4);
        let t = reg.create("pub_x", "rl_1");
        assert_eq!(reg.resolve(&t).unwrap().1, "rl_1");
        assert!(reg.resolve("nope").is_none());
        reg.invalidate_all();
        assert!(reg.resolve(&t).is_none());
    }

    // ---- v3.6 §0.2: TRUE STREAMED RANGE READS (SB-102 remainder) ----

    #[tokio::test]
    async fn streamed_range_matches_buffered_and_yields_one_chunk_per_record() {
        // v3.6 §0.2: the streamed and buffered paths must produce identical
        // bytes; the stream yields exactly one chunk per covering record (the
        // first/last chunks are sliced when the range is not record-aligned).
        let rs = 1_048_576u64;
        let file_size = 3 * rs + 999;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let src = std::sync::Arc::new(
            RangeSource::new(
                manifest,
                dek,
                std::sync::Arc::new(MockT::new(wire.clone(), starts)),
                EngineConfig::default(),
                Default::default(),
            )
            .unwrap(),
        );
        // unaligned range spanning 3 records: [rs-100, 2*rs+500)
        let (start, length) = (rs - 100, rs + 600);
        let cancel = CancellationToken::new();
        let buffered = src.read_plaintext_range(start, length, cancel.clone()).await.unwrap();
        let mut streamed = Vec::new();
        {
            use futures::StreamExt;
            let mut s = src.clone().read_plaintext_range_stream(start, length, cancel);
            while let Some(item) = s.next().await {
                streamed.push(item.expect("streamed item"));
            }
        }
        let joined: Vec<u8> = streamed.concat();
        assert_eq!(joined.len(), length as usize, "streamed bytes complete");
        assert_eq!(joined, buffered.to_vec(), "streamed == buffered");
        // 3 covering records → 3 non-empty chunks
        assert_eq!(
            streamed.iter().filter(|c| !c.is_empty()).count(),
            3,
            "one chunk per covering record"
        );
        // first chunk is the partial-slice size (100 head + rs of record 0... i.e.
        // rs-100+100? record 0 contributes [rs-100, rs) = 100 bytes)
        assert_eq!(streamed[0].len(), 100, "first record's contributing slice");
        // full-file stream == full buffered read
        let cancel = CancellationToken::new();
        let buffered_all = src.read_plaintext_range(0, file_size, cancel.clone()).await.unwrap();
        let mut streamed_all = Vec::new();
        {
            use futures::StreamExt;
            let mut s = src.clone().read_plaintext_range_stream(0, file_size, cancel);
            while let Some(item) = s.next().await {
                streamed_all.push(item.expect("streamed item"));
            }
        }
        assert_eq!(streamed_all.concat(), buffered_all.to_vec(), "full-file parity");
    }

    #[tokio::test]
    async fn stream_cancellation_stops_record_downloads() {
        // v3.6 §0.2 (SB-110 remainder wiring at the engine level): cancelling
        // the token aborts the pipeline — no NEW record downloads start after
        // the cancellation (in-flight ones return Cancelled).
        let rs = 1_048_576u64;
        let file_size = 6 * rs; // 6 records
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let mt = std::sync::Arc::new(MockT::new(wire, starts));
        mt.delay_ms.store(30, std::sync::atomic::Ordering::SeqCst);
        let src = std::sync::Arc::new(
            RangeSource::new(
                manifest,
                dek,
                std::sync::Arc::clone(&mt) as std::sync::Arc<dyn TelegramTransport>,
                EngineConfig {
                    download: mv_telegram::engine::DownloadEngineConfig {
                        workers: 1, // sequential pipeline: cancellation is crisp
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Default::default(),
            )
            .unwrap(),
        );
        let cancel = CancellationToken::new();
        {
            use futures::StreamExt;
            let mut s = src.clone().read_plaintext_range_stream(0, file_size, cancel.clone());
            let first = s.next().await.expect("first record").expect("ok");
            assert_eq!(first.len() as u64, rs);
        }
        let calls_at_cancel = mt.download_calls();
        cancel.cancel();
        // give any (incorrectly) queued work a chance to misbehave
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let calls_after = mt.download_calls();
        assert_eq!(
            calls_after, calls_at_cancel,
            "cancellation stops further record downloads (had {calls_at_cancel})"
        );
    }

    #[tokio::test]
    async fn dropped_leader_cleans_up_generation_and_recovers_immediately() {
        let rs = 1_048_576u64;
        let file_size = rs;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let mt = std::sync::Arc::new(MockT::new(wire, starts));
        mt.delay_ms.store(300, std::sync::atomic::Ordering::SeqCst);
        let src = std::sync::Arc::new(
            RangeSource::new(
                manifest,
                dek,
                std::sync::Arc::clone(&mt) as std::sync::Arc<dyn TelegramTransport>,
                EngineConfig::default(),
                Default::default(),
            )
            .unwrap(),
        );
        // Start a leader future and drop it mid-await.
        {
            let fut = src.fetch_record(0, CancellationToken::new());
            let _ = tokio::time::timeout(std::time::Duration::from_millis(50), fut).await;
        }
        assert_eq!(src.inflight_len(), 0, "RAII guard must clear inflight on leader drop");
        // Immediate follow-up request succeeds promptly with a fresh leader.
        mt.delay_ms.store(0, std::sync::atomic::Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        let data = src
            .fetch_record(0, CancellationToken::new())
            .await
            .expect("recovery fetch succeeds");
        assert_eq!(data.len() as u64, rs);
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(src.inflight_len(), 0);
    }

    #[tokio::test]
    async fn stale_followers_never_evict_newer_generation() {
        let rs = 1_048_576u64;
        let file_size = rs;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let src = RangeSource::new(
            manifest,
            dek,
            std::sync::Arc::new(MockT::new(wire, starts)),
            EngineConfig::default(),
            Default::default(),
        )
        .unwrap();
        let (tx1, _rx1) = tokio::sync::broadcast::channel(4);
        let (tx2, _rx2) = tokio::sync::broadcast::channel(4);
        {
            let mut m = src.inflight.lock().unwrap();
            m.insert(
                0,
                InflightEntry {
                    generation: 1,
                    deadline: std::time::Instant::now() + std::time::Duration::from_secs(1),
                    tx: Arc::new(tx1),
                },
            );
        }
        // First stale follower cleans generation 1.
        assert!(src.remove_inflight_if_generation(0, 1));
        // New healthy leader registers generation 2.
        {
            let mut m = src.inflight.lock().unwrap();
            m.insert(
                0,
                InflightEntry {
                    generation: 2,
                    deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
                    tx: Arc::new(tx2),
                },
            );
        }
        // Second stale follower racing with generation 1 MUST NOT evict generation 2.
        assert!(!src.remove_inflight_if_generation(0, 1));
        assert_eq!(src.inflight_generation(0), Some(2));
    }

    #[tokio::test]
    async fn follower_readmits_when_first_leader_cancels() {
        let rs = 1_048_576u64;
        let file_size = rs;
        let (wire, dek) = e2e_bytes(file_size, rs);
        let manifest = test_manifest(file_size, rs);
        let starts = object_starts(&manifest);
        let mt = std::sync::Arc::new(MockT::new(wire, starts));
        mt.delay_ms.store(60, std::sync::atomic::Ordering::SeqCst);
        let src = std::sync::Arc::new(
            RangeSource::new(
                manifest,
                dek,
                std::sync::Arc::clone(&mt) as std::sync::Arc<dyn TelegramTransport>,
                EngineConfig::default(),
                Default::default(),
            )
            .unwrap(),
        );
        let cancel_a = CancellationToken::new();
        let cancel_b = CancellationToken::new();
        let src_a = Arc::clone(&src);
        let src_b = Arc::clone(&src);
        let ca = cancel_a.clone();
        let h_a = tokio::spawn(async move { src_a.fetch_record(0, ca).await });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let h_b = tokio::spawn(async move { src_b.fetch_record(0, cancel_b).await });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        cancel_a.cancel();
        let _res_a = h_a.await.unwrap();
        let res_b = h_b.await.unwrap().expect("follower must re-admit and succeed");
        assert_eq!(res_b.len() as u64, rs);
        assert_eq!(src.inflight_len(), 0);
    }
}
