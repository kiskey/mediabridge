//! serve (SRD §14.1): local HTTP server (media + Stremio add-on), session
//! lifecycle, engine wiring. Offline-safe: serves the local SQLite catalog.

use crate::config::Config;
use anyhow::Result;
use mv_engine::RangeSource;
use mv_protocol::Manifest;
use anyhow::anyhow;
use mv_http::{
    CatalogMeta, MetaResponse, MetaVideo, ResolvedSession, ServerCore, StreamHints, StreamResponse,
    SubtitleResponse,
};
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// The concrete ServerCore: SQLite catalog + per-release RangeSource handles.
pub struct BridgeCore {
    pub cfg: Config,
    pub conn: std::sync::Mutex<Connection>,
    pub db_path: PathBuf,
    /// Playback sessions. M11.4 fix: entries are TTL-bounded (created_at +
    /// `playback.session_ttl_hours`) AND hard-capped — the old unbounded map
    /// leaked one entry per `/stremio/stream` call forever (a Stremio client
    /// polling streams would grow it without end; the `session_ttl_hours` /
    /// `session_idle_timeout_seconds` config knobs were never enforced).
    pub sessions: Mutex<HashMap<String, (ResolvedSession, std::time::Instant)>>,
    /// v3.8 (SRD §R): playback engines, LRU-bounded by
    /// `playback.max_active_engines` (default 8). Each engine owns a record
    /// cache and the unwrapped DEK (Zeroizing); the OLD unbounded HashMap let
    /// N releases hold N × memory_mib with no ceiling. Eviction drops the
    /// engine's DEK + record cache (a later request rebuilds it in < 1 ms —
    /// one DEK unwrap, §6.4); the persistent disk cache is never touched.
    /// The cached envelope bytes make the entry SELF-VALIDATING (§C
    /// PERF-22): if the release's manifest_cache row changed (channel
    /// migration, re-publish), the stale engine is evicted and rebuilt —
    /// never served.
    pub engines: Mutex<lru::LruCache<String, (Vec<u8>, Arc<RangeSource>)>>,
    pub transport: Option<Arc<dyn mv_telegram::TelegramTransport>>,
    /// v3.6 (SB-104, review §7D): ONE health table shared by every lazy
    /// per-release engine — a replica that fails for one release's viewers is
    /// immediately deprioritized for every other release on the same channel.
    pub replica_health: Arc<mv_engine::ReplicaHealth>,
    /// v3.6 (SB-103/SB-110, review §7B/§7E): per-release playback cursor for
    /// the adaptive bounded prefetch (sequential window growth, seek reset,
    /// cancellation of obsolete prefetches). Arc-shared so the STREAMED
    /// serving path can update it from inside the body stream (§0.2).
    prefetch: Arc<Mutex<HashMap<String, PrefetchState>>>,
    /// M11.4 live-test fix (found live): the encrypted disk record cache
    /// (§14.7) existed but was NEVER wired into serve — engines ran with
    /// EngineConfig::default() (memory LRU only), so `[cache] disk_enabled`
    /// was silently ignored and every restart lost the whole cache.
    disk_cache: Option<Arc<mv_engine::disk_cache::DiskCache>>,
    /// v3.8 (SRD §T): bounded seek-latency sample ring (last 1024 seeks,
    /// milliseconds) for the doctor's p50/p95/p99 diagnostics.
    pub seek_samples: std::sync::Arc<Mutex<std::collections::VecDeque<u128>>>,
    /// v3.8 (SRD §T): time-to-first-playable-byte samples (last 1024 streamed
    /// bodies, milliseconds) — elapsed from request to the FIRST record yield.
    /// Arc-shared so the STREAMED body path can record from inside the stream.
    pub ttfb_samples: std::sync::Arc<Mutex<std::collections::VecDeque<u128>>>,
    /// 30.8 audit §8.1: FULL-RANGE completion samples (last 1024, ms) — a
    /// SEPARATE distribution from TTFB/seek samples; mixing the two in one
    /// percentile series made the seek p50/p95/p99 meaningless.
    pub range_complete_samples: std::sync::Arc<Mutex<std::collections::VecDeque<u128>>>,
    /// 30.8 audit §5: engine-initialization samples (last 1024, ms) —
    /// request-to-engine-ready, measured separately so a slow DB/DEK-unwrap
    /// cold start is visible instead of hidden inside first-byte latency.
    pub engine_init_samples: std::sync::Arc<Mutex<std::collections::VecDeque<u128>>>,
    /// 30.8 audit §4.1: ONE Telegram governor shared by EVERY playback
    /// engine (flood-wait cooldowns + the account-wide GetFile read budget).
    /// A cooldown observed while playing release A now also gates release B
    /// on the same Telegram account.
    pub read_governor: Arc<mv_telegram::TelegramGovernor>,
    /// 30.8 audit §8.3: process-level playback counters. Engines record into
    /// their own Arc<RangeStats>; this registry keeps a reference to EVERY
    /// engine ever built, so LRU eviction no longer erases historical
    /// counters from the doctor/diagnostics snapshot.
    pub stats_registry: Mutex<Vec<Arc<mv_engine::RangeStats>>>,
    /// 30.8 audit §5 (patch 3): per-release engine-creation singleflight —
    /// concurrent first requests for the same release wait for the first
    /// builder instead of each rebuilding the engine (DB read + DEK unwrap).
    engine_build_locks: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// v3.6 SB-103: the per-release playback/prefetch cursor.
#[derive(Default)]
pub struct PrefetchState {
    last_end: Option<u64>,
    window: u32,
    token: Option<CancellationToken>,
}

/// v3.6 SB-103: adaptive window rule (pure, unit-tested):
/// a request that CONTINUES the previous one grows the window by one
/// (bounded by the configured cap); a seek resets it to 1.
pub fn next_prefetch_window(
    prev_last_end: Option<u64>,
    start: u64,
    prev_window: u32,
    cap: u32,
) -> u32 {
    if cap == 0 {
        return 0; // prefetch disabled
    }
    let continuing = prev_last_end == Some(start);
    if continuing {
        (prev_window + 1).min(cap)
    } else {
        1.min(cap)
    }
}

impl BridgeCore {
    pub fn new(cfg: Config, db_path: PathBuf) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = mv_store::open(&db_path)?;
        mv_store::migrate(&conn, "streambridge")?;
        // M11.4: build the disk cache BEFORE the struct literal moves cfg/conn
        let disk_cache = disk_cache_for(&cfg, &db_path, &conn);
        // v3.8 §R: LRU-bounded engine registry
        let engine_cap = std::num::NonZeroUsize::new(cfg.playback.max_active_engines.max(1)).unwrap();
        // 30.8 audit §4.1/§4.2: the shared account-wide governor, with the
        // configured account GetFile read budget.
        let read_governor = Arc::new(mv_telegram::TelegramGovernor::with_read_admission(
            mv_telegram::governor::DEFAULT_GLOBAL_UPLOAD_INFLIGHT,
            mv_telegram::governor::DEFAULT_CHANNEL_UPLOAD_INFLIGHT,
            cfg.download.read_inflight.max(1),
        ));
        Ok(Self {
            cfg,
            conn: std::sync::Mutex::new(conn),
            db_path,
            sessions: Mutex::new(HashMap::new()),
            engines: Mutex::new(lru::LruCache::new(engine_cap)),
            transport: None,
            replica_health: Arc::new(mv_engine::ReplicaHealth::default()),
            prefetch: Arc::new(Mutex::new(HashMap::new())),
            disk_cache,
            seek_samples: std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new())),
            ttfb_samples: std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new())),
            range_complete_samples: std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new())),
            engine_init_samples: std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new())),
            read_governor,
            stats_registry: Mutex::new(Vec::new()),
            engine_build_locks: tokio::sync::Mutex::new(HashMap::new()),
        })
    }

    fn container_for(&self, release_id: &str) -> Option<String> {
        // Playback-audit P2: parse the FULL extension (substr(-3) turned
        // `.webm` into `ebm`) and prefer the manifest's container claim when
        // present. Normalize aliases before MIME mapping.
        let conn = self.conn.lock().unwrap();
        // manifest container claim, when the envelope is cached and parses
        let claimed: Option<String> = conn
            .query_row(
                "SELECT envelope FROM manifest_cache WHERE release_id=?1 ORDER BY fetched_at DESC LIMIT 1",
                [release_id],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .ok()
            .and_then(|b| serde_json::from_slice::<mv_protocol::Manifest>(&b).ok())
            .and_then(|m| m.release.container);
        claimed.or_else(|| {
            conn.query_row(
                    "SELECT original_filename FROM release WHERE release_id=?1",
                    [release_id],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .and_then(|f| {
                    let lower = f.to_lowercase();
                    let ext = lower.rsplit('.').next().filter(|e| *e != lower)?;
                    Some(ext.to_string())
                })
        })
    }
}

#[async_trait::async_trait]
impl ServerCore for BridgeCore {
    fn session(&self, token: &str) -> Option<ResolvedSession> {
        let mut m = self.sessions.lock().unwrap();
        // enforce TTL on lookup too (a serve process running for weeks
        // otherwise keeps serving stale tokens)
        let ttl = std::time::Duration::from_secs(
            self.cfg.playback.session_ttl_hours.max(1) * 3600,
        );
        match m.get(token) {
            Some((r, created)) => {
                if std::time::Instant::now().duration_since(*created) > ttl {
                    m.remove(token);
                    None
                } else {
                    Some(r.clone())
                }
            }
            None => None,
        }
    }

    fn create_session(&self, publisher_id: &str, release_id: &str) -> String {
        let mut tok = [0u8; 16];
        use rand::RngCore;
        rand::rngs::OsRng.fill_bytes(&mut tok);
        let token = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, tok);
        let mut m = self.sessions.lock().unwrap();
        let ttl = std::time::Duration::from_secs(
            self.cfg.playback.session_ttl_hours.max(1) * 3600,
        );
        let now = std::time::Instant::now();
        m.retain(|_, (_, created)| now.duration_since(*created) < ttl);
        if m.len() >= 4096 {
            // hard cap (M11.4): evict the oldest quarter beyond the cap
            let mut by_age: Vec<(String, std::time::Instant)> =
                m.iter().map(|(k, (_, t))| (k.clone(), *t)).collect();
            by_age.sort_by_key(|(_, t)| *t);
            for (k, _) in by_age.into_iter().take(1024) {
                m.remove(&k);
            }
        }
        m.insert(
            token.clone(),
            (
                ResolvedSession {
                    publisher_id: publisher_id.to_string(),
                    release_id: release_id.to_string(),
                },
                now,
            ),
        );
        token
    }

    fn container_of(&self, release_id: &str) -> Option<String> {
        self.container_for(release_id)
    }

    fn catalog(&self, kind: &str, search: Option<&str>, skip: usize) -> Vec<CatalogMeta> {
        let query = match search {
            Some(s) => mv_store::SearchQuery::Text(s.to_string()),
            None => mv_store::SearchQuery::Text(String::new()),
        };
        let limit = 100;
        let rows = if search.is_none() {
            self.list_catalog(kind, skip)
        } else {
            mv_store::search(&self.conn.lock().unwrap(), &query, limit, skip)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.kind == kind)
                .map(|r| (r.title_id, r.primary_title.clone(), r.year))
                .collect::<Vec<_>>()
        };
        rows.into_iter()
            .map(|(title_id, title, year)| CatalogMeta {
                id: title_id,
                type_: kind.to_string(),
                name: title,
                poster: None,
                releaseInfo: year.map(|y| y.to_string()),
            })
            .collect()
    }

    fn meta(&self, kind: &str, id: &str) -> Option<MetaResponse> {
        let c = self.conn.lock().unwrap();
        let (title, year, synopsis, genres, poster): (String, Option<i64>, Option<String>, Option<String>, Option<String>) =
            c.query_row(
                    "SELECT primary_title, year, NULL, NULL, NULL FROM catalog_entry
                     WHERE title_id=?1 AND kind=?2 LIMIT 1",
                    rusqlite::params![id, kind],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .ok()?;
        let videos: Option<Vec<MetaVideo>> = if kind == "series" {
            let mut st = c
                .prepare(
                    "SELECT release_id, season, episode, primary_title FROM catalog_entry
                     WHERE title_id=?1 AND kind='episode' AND status='active' ORDER BY season, episode",
                )
                .ok()?;
            let rows: Vec<MetaVideo> = st
                .query_map([id], |r| {
                    Ok(MetaVideo {
                        id: format!("{id}:{}:{}", r.get::<_, Option<i64>>(1)?.unwrap_or(1), r.get::<_, Option<i64>>(2)?.unwrap_or(1)),
                        title: format!(
                            "S{}:E{} {}",
                            r.get::<_, Option<i64>>(1)?.unwrap_or(1),
                            r.get::<_, Option<i64>>(2)?.unwrap_or(1),
                            r.get::<_, String>(3)?
                        ),
                        season: r.get::<_, Option<i64>>(1)?.unwrap_or(1),
                        episode: r.get::<_, Option<i64>>(2)?.unwrap_or(1),
                        released: None,
                        overview: None,
                    })
                })
                .ok()?
                .filter_map(|r| r.ok())
                .collect();
            Some(rows)
        } else {
            None
        };
        Some(MetaResponse {
            id: id.to_string(),
            type_: kind.to_string(),
            name: title,
            releaseInfo: year.map(|y| y.to_string()),
            poster,
            background: None,
            description: synopsis,
            genres: genres.map(|g| vec![g]),
            runtime: None, // only when duration_seconds known — never invented
            videos,
        })
    }

    fn streams(&self, kind: &str, id: &str) -> Vec<StreamResponse> {
        // v3.2 §14.10: resolution ladder — every quality of the matched title,
        // sorted best-first, deduped by manifest_hash (§15.6 preserved)
        let c = self.conn.lock().unwrap();
        let rows = match mv_store::resolve_streams(&c, kind, id) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.into_iter()
            .map(|r| {
                let mut desc: Vec<String> = Vec::new();
                if let Some(x) = &r.resolution { desc.push(x.clone()); }
                if let Some(x) = &r.codec { desc.push(x.clone()); }
                if let Some(x) = &r.hdr { desc.push(x.clone()); }
                desc.push(format!("{:.1} GB", r.size as f64 / 1e9));
                StreamResponse {
                    name: format!("MV • {}", r.publisher_id),
                    description: desc.join(" • "),
                    url: format!("session:{}", r.release_id),
                    behaviorHints: StreamHints { notWebReady: false },
                }
            })
            .collect()
    }

    fn subtitles(&self, _kind: &str, _id: &str) -> Vec<SubtitleResponse> {
        Vec::new() // external subtitle assets only; never claim embedded extraction
    }

    async fn read_range(&self, release_id: &str, start: u64, length: u64, cancel: CancellationToken) -> Result<bytes::Bytes, String> {
        // 30.8 audit §8.1: the timer starts at REQUEST entry (before the
        // engine lookup/build) so engine initialization is no longer an
        // unmeasured interval hidden from seek latency.
        let t0 = std::time::Instant::now();
        let arc = self.engine_for(release_id).await?;
        {
            let mut s = self.engine_init_samples.lock().unwrap();
            if s.len() >= 1024 {
                s.pop_front();
            }
            s.push_back(t0.elapsed().as_millis());
        }
        // v3.6 SB-102: no outer lock — RangeSource is internally synchronized;
        // concurrent viewers of one release fetch in parallel with singleflight.
        let res = arc.read_plaintext_range(start, length, cancel).await;
        // v3.8 §T: record the seek latency sample (bounded ring)
        {
            let mut s = self.seek_samples.lock().unwrap();
            if s.len() >= 1024 {
                s.pop_front();
            }
            s.push_back(t0.elapsed().as_millis());
        }
        if res.is_ok() {
            self.spawn_adaptive_prefetch(release_id, arc, start, start + length);
        }
        res.map_err(|e| e.to_string())
    }

    async fn read_range_stream(
        &self,
        release_id: &str,
        start: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> Result<mv_http::RecordStream, String> {
        // v3.6 §0.2 (SB-102 remainder): TRUE STREAMED BODIES. The engine
        // yields each covering record's slice as it completes; memory is
        // bounded by the download pipeline's in-flight records, not the
        // whole range. No outer lock (SB-102) — concurrent viewers of one
        // release stream in parallel with singleflight coalescing.
        //
        // 30.8 audit §7 (patch 2.6): a NEW seek cancels any obsolete
        // prefetch for this release IMMEDIATELY at request admission — not
        // after the new range completes. Foreground seeks must never wait
        // behind their own superseded background prefetch.
        cancel_obsolete_prefetch(&self.prefetch, release_id, start);
        // 30.8 audit §5/§8.1: the timer starts at REQUEST entry, BEFORE the
        // engine lookup/build, so cold-start setup is included in TTFB and
        // measured separately in engine_init_samples.
        let t0 = std::time::Instant::now();
        let engine = self.engine_for(release_id).await?;
        {
            let mut s = self.engine_init_samples.lock().unwrap();
            if s.len() >= 1024 {
                s.pop_front();
            }
            s.push_back(t0.elapsed().as_millis());
        }
        // v3.6 SB-103: fire the adaptive prefetch when the LAST record is
        // yielded — a client that disconnects mid-body cancels instead, so an
        // abandoned request never warms the cache.
        let cap = self.cfg.playback.head_prefetch_records.min(u32::MAX as u64) as u32;
        let m = engine.manifest();
        let n = m.release.file_size;
        let rs = m.encryption.record_size.max(1);
        let s = start.min(n);
        let e = s.checked_add(length).unwrap_or(n).min(n);
        let i0 = s / rs;
        let i1 = if e > s { (e - 1) / rs } else { i0.saturating_sub(1) };
        let total = (i1 - i0 + 1) as usize;
        let state = self.prefetch.clone();
        let rid = release_id.to_string();
        let eng = engine.clone();
        // v3.8 (§T): time-to-first-playable-byte — from request start to the
        // FIRST record yield of the streamed body.
        let ttfb = self.ttfb_samples.clone();
        // 30.8 audit §8.1: seek latency (time to first playable byte) and
        // full-range completion are SEPARATE distributions — TTFB on the
        // first yield feeds ttfb_samples + seek_samples; the completion
        // sample feeds range_complete_samples only. Never mix the two in
        // one percentile histogram.
        let seek_samples = self.seek_samples.clone();
        let complete_samples = self.range_complete_samples.clone();
        let inner = engine
            .clone()
            .read_plaintext_range_stream(start, length, cancel);
        use futures::StreamExt;
        let stream = inner.enumerate().map(move |(k, item)| {
            if k == 0 {
                let mut s = ttfb.lock().unwrap();
                if s.len() >= 1024 {
                    s.pop_front();
                }
                s.push_back(t0.elapsed().as_millis());
                // audit P1: TTFB doubles as the seek-latency sample for the
                // streamed route (time to first playable byte after a seek)
                let mut sk = seek_samples.lock().unwrap();
                if sk.len() >= 1024 {
                    sk.pop_front();
                }
                sk.push_back(t0.elapsed().as_millis());
                // 30.10: ALSO fire adaptive prefetch at the FIRST record —
                // open-ended `Range: bytes=0-` requests never reach
                // `k + 1 == total` until EOF, so the old single trigger
                // point meant sequential playback NEVER prefetched during
                // the initial open-ended request (diagnostics showed
                // prefetch started: 0 while 4 MB streamed). Prefetch is
                // BACKGROUND priority (3.9): it yields instantly whenever
                // the foreground read is blocked, so triggering earlier is
                // safe. The k+1==total trigger below re-fires with the
                // updated window on completion.
                trigger_adaptive_prefetch(&state, cap, &rid, &eng, start, e);
            }
            if k + 1 == total {
                trigger_adaptive_prefetch(&state, cap, &rid, &eng, start, e);
                // range completed successfully — its own distribution (§8.1)
                let mut sk = complete_samples.lock().unwrap();
                if sk.len() >= 1024 {
                    sk.pop_front();
                }
                sk.push_back(t0.elapsed().as_millis());
            }
            item.map_err(|err| err.to_string())
        });
        Ok(Box::pin(stream))
    }

    fn manifest_of(&self, release_id: &str) -> Option<Arc<Manifest>> {
        // manifests are cached in manifest_cache as signed envelope bytes
        self.manifest_row_of(release_id).map(|(_, m)| m)
    }
}

/// 30.8 audit §7 (patch 2.6): cancel obsolete prefetch AT SEEK ADMISSION.
/// A new request that does NOT continue the previous sequential cursor
/// (i.e. it is a seek) immediately cancels this release's in-flight
/// prefetch token — before the new range starts fetching — so background
/// Telegram work stops competing with the foreground seek. Sequential
/// continuations leave the running prefetch alone.
fn cancel_obsolete_prefetch(
    state: &Arc<Mutex<HashMap<String, PrefetchState>>>,
    release_id: &str,
    req_start: u64,
) {
    let m = state.lock().unwrap();
    if let Some(st) = m.get(release_id) {
        let is_continuation = st.last_end == Some(req_start);
        if !is_continuation {
            if let Some(t) = &st.token {
                t.cancel();
            }
        }
    }
}

/// v3.6 (SB-103 + SB-110, review §7B/§7E): after a served range, warm the
/// cache with the NEXT `window` records behind a cancellable token. Called
/// from BOTH the buffered path (`read_range`) and the streamed body path
/// (when the LAST record is yielded — §0.2). Sequential playback grows the
/// window (bounded by `playback.head_prefetch_records`, 0 = disabled); a
/// seek CANCELS the in-flight prefetch immediately (an abandoned request
/// never keeps consuming Telegram bandwidth).
fn trigger_adaptive_prefetch(
    state: &Arc<Mutex<HashMap<String, PrefetchState>>>,
    cap: u32,
    release_id: &str,
    engine: &Arc<RangeSource>,
    req_start: u64,
    req_end: u64,
) {
    if cap == 0 {
        return;
    }
    let (window, token) = {
        let mut m = state.lock().unwrap();
        let st = m.entry(release_id.to_string()).or_default();
        // SB-110: any in-flight prefetch for this release is obsolete
        if let Some(t) = &st.token {
            t.cancel();
        }
        let window = next_prefetch_window(st.last_end, req_start, st.window, cap);
        st.window = window;
        st.last_end = Some(req_end);
        let tok = CancellationToken::new();
        st.token = Some(tok.clone());
        (window, tok)
    };
    if window == 0 {
        return;
    }
    let engine = engine.clone();
    tokio::spawn(async move {
        // records are large (1–4 MiB): only ever ONE background prefetch
        // task per release, cancelled by the next seek (SB-110)
        let first_idx = engine.record_index_at(req_end);
        engine.prefetch_records(first_idx, window as u64, token).await;
    });
}

impl BridgeCore {
    /// v3.8 (SRD §C PERF-22): the LATEST manifest row for a release —
    /// (envelope bytes, parsed manifest). The envelope bytes are the engine
    /// cache's freshness token: a changed row invalidates the cached engine.
    fn manifest_row_of(&self, release_id: &str) -> Option<(Vec<u8>, Arc<Manifest>)> {
        let c = self.conn.lock().unwrap();
        let bytes: Vec<u8> = c
            .query_row(
                "SELECT envelope FROM manifest_cache WHERE release_id=?1 ORDER BY fetched_at DESC LIMIT 1",
                [release_id],
                |r| r.get(0),
            )
            .ok()?;
        let m: Result<Manifest, _> = serde_json::from_slice(&bytes);
        match m {
            Ok(m) => Some((bytes, Arc::new(m))),
            Err(_) => None,
        }
    }

    /// v3.6: lazy playback engine construction, shared by the serving path
    /// (read_range) and the `verify-release` diagnostic command (MV-110).
    ///
    /// 30.8 audit §5 (patch 3): per-release BUILD SINGLEFLIGHT — concurrent
    /// first requests for the same release wait on the first builder instead
    /// of each re-running the DB read + DEK unwrap.
    pub async fn engine_for(&self, release_id: &str) -> Result<Arc<RangeSource>, String> {
        // v3.8 §C (PERF-22): fetch the manifest row FIRST; an attached engine
        // is only reused while its envelope is still the current row.
        let row = self.manifest_row_of(release_id);
        {
            let mut engines = self.engines.lock().unwrap();
            // LruCache::get touches the entry (MRU), so eviction targets the
            // least-recently-played release (§R rule 2)
            if let Some((env, a)) = engines.get(release_id) {
                let stale = matches!(&row, Some((renv, _)) if renv != env);
                if !stale {
                    return Ok(a.clone());
                }
                // the manifest changed under a live engine (channel migration,
                // re-publish): evict + rebuild — never serve stale metadata
                engines.pop(release_id);
            }
        }
        // 30.8 audit §5: engine-creation singleflight — grab the per-release
        // build lock, then RE-CHECK the LRU (another waiter may have built it).
        let build_lock = {
            let mut locks = self.engine_build_locks.lock().await;
            std::sync::Arc::clone(locks.entry(release_id.to_string()).or_insert_with(|| {
                std::sync::Arc::new(tokio::sync::Mutex::new(()))
            }))
        };
        let _guard = build_lock.lock().await;
        {
            let mut engines = self.engines.lock().unwrap();
            if let Some((env, a)) = engines.get(release_id) {
                let stale = matches!(&row, Some((renv, _)) if renv != env);
                if !stale {
                    return Ok(a.clone());
                }
                engines.pop(release_id);
            }
        }
        // Lazy playback engine (SRD §14.3): build a RangeSource from
        // the cached signed manifest + bootstrap-derived catalog key
        // on first use, instead of failing with "no engine".
        let transport = self.transport.clone().ok_or_else(|| {
            "no telegram transport (live-telegram build + session file required)".to_string()
        })?;
        let (envelope, manifest) = row.ok_or_else(|| "manifest missing".to_string())?;
        let (secret, salt) = {
            let c = self.conn.lock().unwrap();
            c.query_row(
                "SELECT catalog_secret, catalog_salt FROM publisher WHERE publisher_id=?1",
                [manifest.publisher_id.as_str()],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .map_err(|e| format!("publisher key material: {e}"))?
        };
        let kwk = mv_crypto::derive_key_wrap_key(&secret, &salt)
            .map_err(|e| format!("catalog key: {e}"))?;
        let rid = mv_engine::range::release_id_bytes(&manifest)
            .map_err(|e| format!("release id: {e}"))?;
        let dek = mv_engine::session::unwrap_session_dek(&manifest, &kwk, &rid)
            .map_err(|e| format!("dek unwrap: {e}"))?;
        // v3.8 (SRD §R rule 1): per-engine cache share —
        // min(memory_mib, memory_total_mib / max_active_engines), so the SUM
        // over all live engines can never exceed cache.memory_total_mib.
        let per_engine_mib = (self.cfg.cache.memory_total_mib
            / self.cfg.playback.max_active_engines.max(1))
            .max(1)
            .min(self.cfg.cache.memory_mib.max(1));
        // 30.8 audit §4.1 / 3.9 §4.1 (completed): resolve the SHARED account
        // governor BEFORE the transport is moved into the engine. When the
        // transport SELF-GOVERNS (LiveTransport — every RPC it issues,
        // including discovery/sync metadata scans, passes its internal
        // governor), the engine uses THE SAME instance so cooldowns learned
        // by ANY traffic on the account gate playback too. The BridgeCore
        // fallback covers mock transports (tests).
        let account_governor = transport
            .account_governor()
            .unwrap_or_else(|| std::sync::Arc::clone(&self.read_governor));
        let src = mv_engine::RangeSource::new(
            (*manifest).clone(),
            dek,
            transport,
            mv_engine::EngineConfig {
                record_cache_mib: per_engine_mib,
                download: mv_telegram::engine::DownloadEngineConfig {
                    part_bytes: self.cfg.download.part_bytes,
                    workers: self.cfg.download.workers.clamp(1, 8),
                    // 30.8 audit §4.2: chunk-level parallelism is a separate
                    // knob — never multiply `workers` at both levels.
                    chunk_workers: self.cfg.download.chunk_workers.clamp(1, 4),
                    timeout_seconds: self.cfg.download.timeout_seconds,
                    // Playback-audit P2: explicit record deadline for the
                    // PRODUCTION engine (no longer inherits the derived
                    // timeout*(retries+1)+15 ≈ 10-minute ceiling). Bounded so a
                    // stuck record cannot hold a range indefinitely: 60 s is
                    // well above normal Telegram record latency but far below
                    // the derived default.
                    record_deadline_seconds: Some(60),
                    ..Default::default()
                },
                disk_cache: self.disk_cache.clone(),
                governor: Some(account_governor),
            },
            self.replica_health.clone(),
        )
        .map_err(|e| format!("engine: {e}"))?;
        let a = std::sync::Arc::new(src);
        // 30.8 audit §8.3: register the engine's counters in the
        // process-level registry so LRU eviction can't erase history.
        {
            let mut reg = self.stats_registry.lock().unwrap();
            if reg.len() >= 256 {
                // bound the registry; the oldest entries' engines are long gone
                let excess = reg.len() - 256;
                reg.drain(..excess);
            }
            reg.push(std::sync::Arc::clone(&a.stats));
        }
        self.engines
            .lock()
            .unwrap()
            .put(release_id.to_string(), (envelope, a.clone()));
        Ok(a)
    }

    /// v3.8 (SRD §T): aggregate playback telemetry of all live engines plus
    /// seek-latency percentiles (p50/p95/p99, ms) — surfaced by `doctor`.
    /// Duplicate-request suppression = coalesced_followers (singleflight
    /// viewers served without a second download); RPC-per-seek ≈
    /// network_fetches / seek_samples for cold-cache reads.
    pub fn playback_telemetry(
        &self,
    ) -> (mv_engine::RangeStatsSnapshot, usize, Option<(u128, u128, u128)>) {
        let mut agg = mv_engine::RangeStatsSnapshot::default();
        let engines_alive;
        {
            let engines = self.engines.lock().unwrap();
            engines_alive = engines.len();
        }
        // 30.8 audit §8.3: sum the PROCESS-LEVEL registry (every engine ever
        // built) instead of only live LRU entries — eviction/rebuild no
        // longer resets the counters shown in diagnostics.
        {
            let reg = self.stats_registry.lock().unwrap();
            for stats in reg.iter() {
                let s = stats.snapshot();
                agg.mem_hits += s.mem_hits;
                agg.disk_hits += s.disk_hits;
                agg.network_fetches += s.network_fetches;
                agg.coalesced_followers += s.coalesced_followers;
                agg.bytes_downloaded += s.bytes_downloaded;
                agg.bytes_served += s.bytes_served;
                agg.prefetch_records_started += s.prefetch_records_started;
                agg.prefetch_records_aborted += s.prefetch_records_aborted;
            }
        }
        let pct = {
            let s = self.seek_samples.lock().unwrap();
            if s.is_empty() {
                None
            } else {
                let mut v: Vec<u128> = s.iter().copied().collect();
                v.sort_unstable();
                let at = |q: f64| {
                    let idx = ((v.len() as f64 * q).ceil() as usize)
                        .saturating_sub(1)
                        .min(v.len() - 1);
                    v[idx]
                };
                Some((at(0.50), at(0.95), at(0.99)))
            }
        };
        (agg, engines_alive, pct)
    }

    /// v3.8 (§T): p50 time-to-first-playable-byte (ms) over the sample ring.
    pub fn ttfb_p50(&self) -> Option<u128> {
        let s = self.ttfb_samples.lock().unwrap();
        if s.is_empty() {
            return None;
        }
        let mut v: Vec<u128> = s.iter().copied().collect();
        v.sort_unstable();
        Some(v[((v.len() as f64 * 0.50).ceil() as usize).saturating_sub(1).min(v.len() - 1)])
    }

    /// 30.8 audit §8.1: p50/p95/p99 of FULL-RANGE completion times — a
    /// separate distribution from seek/TTFB latency.
    pub fn range_complete_percentiles(&self) -> Option<(u128, u128, u128)> {
        let s = self.range_complete_samples.lock().unwrap();
        if s.is_empty() {
            return None;
        }
        let mut v: Vec<u128> = s.iter().copied().collect();
        v.sort_unstable();
        let at = |q: f64| {
            let idx = ((v.len() as f64 * q).ceil() as usize)
                .saturating_sub(1)
                .min(v.len() - 1);
            v[idx]
        };
        Some((at(0.50), at(0.95), at(0.99)))
    }

    /// 30.8 audit §5: p50 engine-initialization time (request-to-engine-ready),
    /// measured separately from first-byte latency.
    pub fn engine_init_p50(&self) -> Option<u128> {
        let s = self.engine_init_samples.lock().unwrap();
        if s.is_empty() {
            return None;
        }
        let mut v: Vec<u128> = s.iter().copied().collect();
        v.sort_unstable();
        Some(v[((v.len() as f64 * 0.50).ceil() as usize).saturating_sub(1).min(v.len() - 1)])
    }

    /// v3.6 (SB-103 + SB-110, review §7B/§7E): after serving a range, warm the
    /// cache with the NEXT `window` records behind a cancellable token.
    /// Sequential playback grows the window (bounded by
    /// `playback.head_prefetch_records`, 0 = disabled); a seek CANCELS the
    /// in-flight prefetch immediately (an abandoned request never keeps
    /// consuming Telegram bandwidth).
    fn spawn_adaptive_prefetch(
        &self,
        release_id: &str,
        engine: Arc<RangeSource>,
        req_start: u64,
        req_end: u64,
    ) {
        let cap = self.cfg.playback.head_prefetch_records.min(u32::MAX as u64) as u32;
        trigger_adaptive_prefetch(&self.prefetch, cap, release_id, &engine, req_start, req_end);
    }

    fn list_catalog(&self, kind: &str, skip: usize) -> Vec<(String, String, Option<i64>)> {
        let conn = mv_store::open(&self.db_path);
        if conn.is_err() {
            return Vec::new();
        }
        let c = conn.unwrap();
        let mut st = match c.prepare(
            "SELECT DISTINCT title_id, primary_title, year FROM catalog_entry
             WHERE kind=?1 AND status='active' ORDER BY primary_title, year LIMIT 100 OFFSET ?2",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows: Vec<(String, String, Option<i64>)> = match st.query_map(rusqlite::params![kind, skip as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        }) {
            Ok(it) => it.filter_map(|r| r.ok()).collect(),
            Err(_) => Vec::new(),
        };
        rows
    }
}

/// Attach an engine (RangeSource) for a release so ranges can be served.
pub fn attach_engine(
    core: &BridgeCore,
    release_id: &str,
    source: RangeSource,
) {
    // v3.8 §R: put (not insert) — LRU eviction applies to attached engines too.
    // The freshness token is the serialized manifest; engine_for evicts the
    // entry if the release's manifest_cache row later diverges (PERF-22).
    let env = serde_json::to_vec(source.manifest()).unwrap_or_default();
    core.engines
        .lock()
        .unwrap()
        .put(release_id.to_string(), (env, Arc::new(source)));
}

/// `streambridge stremio test`: hit every add-on endpoint locally and check CORS.
pub async fn self_test(core: std::sync::Arc<BridgeCore>, cfg: &Config) -> Result<()> {
    let router = mv_http::router(
        core.clone(),
        cfg.stremio.addon_id.clone(),
        "127.0.0.1".into(),
        cfg.network.port,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base = format!("http://{addr}");
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let mut failures = 0usize;
    for kind in ["movie", "series"] {
        let r = client.get(format!("{base}/stremio/catalog/{kind}/library.json")).send().await?;
        if r.headers().get("Access-Control-Allow-Origin").map(|v| v != "*").unwrap_or(true) { failures += 1; }
        let _ = client.get(format!("{base}/stremio/meta/{kind}/mv0000000000000000.json")).send().await?;
        let _ = client.get(format!("{base}/stremio/stream/{kind}/tt0000000.json")).send().await?;
        let _ = client.get(format!("{base}/stremio/subtitles/{kind}/tt0000000.json")).send().await?;
    }
    let r = client.get(format!("{base}/stremio/manifest.json")).send().await?;
    let m: serde_json::Value = r.json().await?;
    if m["id"] != cfg.stremio.addon_id { failures += 1; }
    if failures == 0 {
        println!("stremio test: all endpoints OK");
        Ok(())
    } else {
        Err(anyhow!("{failures} endpoint check(s) failed"))
    }
}

#[cfg(test)]
mod prefetch_tests {
    use super::*;

    #[test]
    fn v36_prefetch_window_adapts() {
        // SB-103: sequential continuation grows the window, bounded by cap;
        // a seek resets it to 1; cap 0 disables prefetch entirely.
        assert_eq!(next_prefetch_window(None, 0, 0, 4), 1, "first request: window 1");
        assert_eq!(next_prefetch_window(Some(1_048_576), 1_048_576, 1, 4), 2, "continuation grows");
        assert_eq!(next_prefetch_window(Some(2_097_152), 2_097_152, 2, 4), 3);
        assert_eq!(next_prefetch_window(Some(3_145_728), 3_145_728, 3, 4), 4);
        assert_eq!(
            next_prefetch_window(Some(4_194_304), 4_194_304, 4, 4),
            4,
            "capped at the configured max"
        );
        assert_eq!(
            next_prefetch_window(Some(4_194_304), 65536, 4, 4),
            1,
            "seek resets the window"
        );
        assert_eq!(next_prefetch_window(Some(0), 0, 3, 0), 0, "cap 0 disables");
    }
}

/// M11.4 live-test fix: build the encrypted-at-rest disk record cache when
/// `[cache] disk_enabled` is set. The cache key is generated ONCE and
/// persisted in the `setting` table so records stay decryptable across
/// restarts (a fresh key per process would make the disk cache useless).
fn disk_cache_for(
    cfg: &Config,
    db_path: &std::path::Path,
    conn: &Connection,
) -> Option<Arc<mv_engine::disk_cache::DiskCache>> {
    if !cfg.cache.disk_enabled || cfg.cache.disk_mib == 0 {
        return None;
    }
    let key = match mv_store::get_setting(conn, "disk_cache_key_b64") {
        Ok(Some(k)) if !k.is_empty() => k,
        _ => {
            let k = mv_engine::disk_cache::DiskCache::generate_key_b64();
            let _ = mv_store::set_setting(conn, "disk_cache_key_b64", &k);
            k
        }
    };
    let dir = db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("cache");
    match mv_engine::disk_cache::DiskCache::open(
        &dir,
        &key,
        cfg.cache.disk_mib as u64 * 1024 * 1024,
    ) {
        Ok(d) => Some(Arc::new(d)),
        Err(e) => {
            tracing::warn!("disk cache disabled (open failed): {e}");
            None
        }
    }
}
