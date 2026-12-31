//! StreamBridge (consumer) core as a callable library (§K.2 bottom branch).
//!
//! The player streams through the engine's loopback HTTP server
//! (`mv_http::router` on `network.bind:network.port`, default 127.0.0.1:9750)
//! — the exact path Stremio uses (§K.1). The UI never reimplements streaming.

use crate::error::{map_anyhow, FfiError, FfiResult};
use crate::settings_contract::SettingsSnapshotDto;
use crate::types::*;
use mv_http::ServerCore;
use mv_protocol::{Bootstrap, Manifest};
use mv_store::SearchQuery;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use anyhow::anyhow;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use streambridge::config::DEFAULT_CONFIG;
use streambridge::serve::BridgeCore;
use streambridge::Config;
use tokio_util::sync::CancellationToken;

struct ServeHandle {
    shutdown: CancellationToken,
    bind: String,
    port: u16,
    /// Playback-audit P1: liveness of the axum serve task. Flipped to false
    /// when the task exits (bind failure, panic, graceful shutdown) —
    /// `serve_status_inner` reports running ONLY while this is true, so a
    /// dead listener can no longer look healthy to the UI/URL-mint path.
    task_alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Follow-up audit §2: shared incremental progress for one discovery run.
pub(crate) struct DiscoveryProgress {
    pub id: u64,
    pub phase: String,
    /// Follow-up2 audit P1.6: set when discovery ACCEPTED new publishers —
    /// Android bumps its publisher-list revision without waiting for the end.
    pub publishers_changed: bool,
    /// Follow-up2 audit P1.5: cancellation was REQUESTED (distinct from the
    /// terminal `cancelled` phase).
    pub cancel_requested: bool,
    pub total_publishers: usize,
    pub completed_publishers: usize,
    pub current_publisher: String,
    pub records_seen: usize,
    pub accepted: usize,
    pub applied_updates: usize,
    pub publishers_failed: usize,
    pub stale: usize,
    pub last_error: Option<String>,
    pub finished: bool,
    pub final_report: Option<SyncReport>,
}

pub(crate) struct DiscoveryRuntime {
    pub progress: Arc<Mutex<DiscoveryProgress>>,
    pub cancel: CancellationToken,
}

pub struct StreamBridgeCore {
    pub(crate) data_dir: PathBuf,
    rt: tokio::runtime::Runtime,
    discovery: Mutex<Option<Arc<DiscoveryRuntime>>>,
    next_discovery_id: std::sync::atomic::AtomicU64,
    /// Follow-up2 audit P1.2: serializes ALL settings/config mutations.
    settings_mutex: Mutex<()>,
    #[cfg(feature = "live-telegram")]
    transport: Mutex<Option<Arc<mv_telegram::LiveTransport>>>,
    #[cfg(feature = "live-telegram")]
    transport_connect_lock: Mutex<()>,
    #[cfg(feature = "live-telegram")]
    last_connect_fail: Mutex<Option<std::time::Instant>>,
    serve: Mutex<Option<ServeHandle>>,
    start_lock: Mutex<()>,
    bridge: Mutex<Option<Arc<BridgeCore>>>,
}

pub(crate) fn open_db(path: &Path) -> FfiResult<Connection> {
    let conn = mv_store::open(path)
        .map_err(|e| FfiError::runtime("E_DB", format!("open {}: {e}", path.display())))?;
    if let Err(e) = mv_store::migrate(&conn, "streambridge") {
        let (ver, fts5) = crate::mvcore::sqlite_diag(&conn);
        return Err(FfiError::runtime(
            "E_DB",
            format!("migrate {} (sqlite={ver}, fts5={fts5}): {e}", path.display()),
        ));
    }
    Ok(conn)
}

pub(crate) fn load_cfg(data_dir: &Path) -> FfiResult<Config> {
    let path = data_dir.join("config.toml");
    Config::load(&path).map_err(|e| FfiError::config("E_CONFIG", e))
}

/// Follow-up audit §6.3: persisted source-specific discovery state
/// (last scan time / counts), separate from the local publisher table.
pub(crate) fn discovery_kv_set(conn: &Connection, key: &str, value: &str) {
    let _ = conn.execute(
        "CREATE TABLE IF NOT EXISTS discovery_state(key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        [],
    );
    let _ = conn.execute(
        "INSERT INTO discovery_state(key, value) VALUES (?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [key, value],
    );
}

pub(crate) fn discovery_kv_get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM discovery_state WHERE key=?1", [key], |r| r.get(0)).ok()
}

/// Follow-up2 audit §2: the INCREMENTAL discovery engine. Updates the shared
/// progress snapshot after EVERY committed publisher batch so Android can
/// render live progress and incremental catalog arrivals.
///
/// Follow-up2 audit P1.4: bounded FETCH concurrency is RETAINED — up to
/// `cfg.sync.max_publishers_parallel` publisher histories are fetched
/// concurrently (network-only half, exactly like `sync_publishers_parallel`),
/// while SQLite applies stay SERIALIZED on the connection, one atomic
/// transaction per publisher, with a progress snapshot after each commit.
///
/// Follow-up2 audit P1.5: cancellation is checked at EVERY phase boundary,
/// before each fetch chunk, after each fetch, and before finalizing.
/// Per-source/per-publisher failures are isolated; only catastrophic
/// failures (no transport, DB errors) return Err (finalized by the caller).
async fn streambridge_discovery_engine(
    cfg: Config,
    conn: Connection,
    transport: Option<Arc<dyn mv_telegram::TelegramTransport>>,
    progress: Arc<Mutex<DiscoveryProgress>>,
    cancel: CancellationToken,
) -> anyhow::Result<SyncReport> {
    let start = std::time::Instant::now();
    let mut lines: Vec<String> = Vec::new();
    let mut records_seen = 0usize;
    let mut accepted = 0usize;
    let mut rejected: Vec<(String, String)> = Vec::new();
    let mut stale: Vec<(String, u64, u64)> = Vec::new();
    let mut last_error: Option<String> = None;
    let now_str = crate::mvcore::iso8601_now_pub();

    let t = match transport {
        Some(t) => t,
        None => {
            let msg = "sync unavailable: telegram transport not configured".to_string();
            {
                let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                p.phase = "failed".into();
                p.last_error = Some(msg.clone());
                p.current_publisher = String::new();
                p.finished = true;
            }
            anyhow::bail!("{msg}");
        }
    };

    // ---- phase 1: directory scan ----
    if cfg.directory.enabled && cfg.discovery.order != "nostr-only" {
        {
            let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
            p.phase = "scanning_directory".into();
        }
        let rep = streambridge::directory::scan(&cfg, t.clone(), &conn, cancel.clone()).await;
        discovery_kv_set(&conn, "last_directory_scan", &now_str);
        discovery_kv_set(&conn, "directory_records_scanned", &rep.records_scanned.to_string());
        match rep.error {
            Some(e) => {
                lines.push(format!("directory scan failed (retriable): {e}"));
                last_error = Some(e);
            }
            None => {
                lines.push(format!("directory scan: {} record(s)", rep.records_scanned));
                // Follow-up2 audit P1.6: newly accepted publishers are visible
                // to Discover WITHOUT waiting for the whole run to finish.
                if !rep.accepted.is_empty() {
                    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                    p.publishers_changed = true;
                }
            }
        }
    }
    if cancel.is_cancelled() {
        return Ok(finish_cancelled(
            &progress, lines, records_seen, accepted, rejected, stale, 0usize, 0usize,
            start.elapsed().as_secs_f64(),
        ));
    }

    // ---- phase 2: nostr fabric ----
    if cfg.nostr.enabled {
        {
            let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
            p.phase = "discovering_nostr".into();
        }
        match streambridge::nostr::fabric_transport() {
            Ok(fab) => {
                match streambridge::nostr::discover_fabric(&cfg, &fab, &conn, cancel.clone()).await {
                    Ok(rep) => {
                        records_seen = rep.records_seen;
                        accepted = rep.accepted.len();
                        rejected = rep.rejected.clone();
                        stale = rep.stale.clone();
                        discovery_kv_set(&conn, "last_nostr_records_seen", &rep.records_seen.to_string());
                        {
                            let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                            p.records_seen = rep.records_seen;
                            p.accepted = rep.accepted.len();
                            p.stale = rep.stale.len();
                            if !rep.accepted.is_empty() {
                                p.publishers_changed = true;
                            }
                        }
                        lines.push(format!(
                            "nostr: {} record(s) seen, {} publisher(s) accepted, {} rejected{}",
                            rep.records_seen,
                            rep.accepted.len(),
                            rep.rejected.len(),
                            if rep.shard_topology_ok { "" } else { " (topology degraded)" }
                        ));
                    }
                    Err(e) => {
                        lines.push(format!(
                            "fabric cycle unavailable ({e}) — continuing with stored publishers"
                        ));
                        last_error = Some(format!("{e}"));
                    }
                }
            }
            Err(e) => lines.push(format!("fabric transport unavailable ({e})")),
        }
    }
    if cancel.is_cancelled() {
        return Ok(finish_cancelled(
            &progress, lines, records_seen, accepted, rejected, stale, 0usize, 0usize,
            start.elapsed().as_secs_f64(),
        ));
    }

    // ---- phase 3: bounded-concurrency incremental sync ----
    let pubs: Vec<Bootstrap> = {
        let mut st = conn
            .prepare("SELECT envelope FROM bootstrap_cache ORDER BY publisher_id")
            .map_err(|e| anyhow::anyhow!("db: {e}"))?;
        let rows = st
            .query_map([], |r| r.get::<_, Vec<u8>>(0))
            .map_err(|e| anyhow::anyhow!("db: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| anyhow::anyhow!("db: {e}"))?;
        rows.into_iter()
            .filter_map(|b| Bootstrap::verify_from_bytes(&b).ok())
            .collect()
    };
    {
        let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
        p.phase = "syncing".into();
        p.total_publishers = pubs.len();
    }
    let parallelism = cfg.sync.max_publishers_parallel.max(1);
    let mut applied = 0usize;
    let mut publishers_failed = 0usize;
    let mut completed = 0usize;

    for chunk in pubs.chunks(parallelism) {
        if cancel.is_cancelled() {
            return Ok(finish_cancelled(
                &progress, lines, records_seen, accepted, rejected, stale, applied,
                publishers_failed, start.elapsed().as_secs_f64(),
            ));
        }
        // (a) plan phase — serial on the connection (Connection is !Sync).
        let plans: Vec<Option<streambridge::sync::SyncPlan>> = chunk
            .iter()
            .map(|b| streambridge::sync::sync_plan(b, &conn).ok())
            .collect();
        {
            let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
            p.current_publisher = chunk
                .first()
                .map(|b| b.display_name.clone())
                .unwrap_or_default();
        }
        // (b) network fetch phase — up to `parallelism` publishers in flight.
        // Boxed so the ready-error path and the real fetch share one type.
        let mut fetches: Vec<
            std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<(i64, Vec<u8>)>>> + Send>>,
        > = Vec::new();
        for (b, plan) in chunk.iter().zip(plans.iter()) {
            if let Some(plan) = plan {
                fetches.push(Box::pin(streambridge::sync::fetch_publisher_messages(
                    b, plan, t.clone(), cancel.clone(),
                )));
            } else {
                fetches.push(Box::pin(std::future::ready(Err(anyhow!("sync plan failed")))));
            }
        }
        let fetched = futures_util::future::join_all(fetches).await;
        if cancel.is_cancelled() {
            return Ok(finish_cancelled(
                &progress, lines, records_seen, accepted, rejected, stale, applied,
                publishers_failed, start.elapsed().as_secs_f64(),
            ));
        }
        // (c) apply phase — SERIAL on the connection, one atomic transaction
        // per publisher, progress snapshot after EVERY commit (audit §2).
        for ((b, plan), res) in chunk.iter().zip(plans.iter()).zip(fetched.into_iter()) {
            let outcome = match (plan, res) {
                (Some(plan), Ok(messages)) => {
                    if cancel.is_cancelled() {
                        Err(anyhow!("sync cancelled"))
                    } else {
                        streambridge::sync::apply_publisher_messages(&conn, b, plan, messages)
                    }
                }
                (_, Err(e)) => Err(e),
                (None, _) => Err(anyhow!("sync plan failed")),
            };
            match outcome {
                Ok(n) => {
                    applied += n;
                    lines.push(format!("{} — {n} metadata update(s) applied", b.display_name));
                }
                Err(e) => {
                    publishers_failed += 1;
                    last_error = Some(format!("{e}"));
                    lines.push(format!("{} failed: {e}", b.display_name));
                }
            }
            completed += 1;
            {
                let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                p.completed_publishers = completed;
                p.applied_updates = applied;
                p.publishers_failed = publishers_failed;
                p.last_error = last_error.clone();
                p.current_publisher = chunk
                    .last()
                    .map(|b| b.display_name.clone())
                    .unwrap_or_default();
            }
        }
    }

    discovery_kv_set(&conn, "last_discovery_finished", &now_str);
    let phase = if publishers_failed > 0 && applied == 0 && !pubs.is_empty() {
        "failed"
    } else {
        "done"
    };
    lines.push(format!(
        "sync done — {applied} metadata updates applied, {} publisher(s) in {:.1}s (fetch parallelism {parallelism})",
        pubs.len(),
        start.elapsed().as_secs_f64()
    ));
    let rep = SyncReport {
        phase: phase.into(),
        lines,
        records_seen,
        accepted,
        rejected,
        publishers_failed,
        applied_updates: applied,
        stale,
        duration_secs: start.elapsed().as_secs_f64(),
    };
    {
        let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
        p.phase = phase.into();
        p.current_publisher = String::new();
        p.finished = true;
        p.final_report = Some(rep.clone());
    }
    Ok(rep)
}

/// Follow-up2 audit P1.5: terminal `cancelled` state — committed batches stay.
#[allow(clippy::too_many_arguments)]
fn finish_cancelled(
    progress: &Arc<Mutex<DiscoveryProgress>>,
    lines: Vec<String>,
    records_seen: usize,
    accepted: usize,
    rejected: Vec<(String, String)>,
    stale: Vec<(String, u64, u64)>,
    applied: usize,
    publishers_failed: usize,
    duration_secs: f64,
) -> SyncReport {
    let rep = SyncReport {
        phase: "cancelled".into(),
        lines,
        records_seen,
        accepted,
        rejected,
        publishers_failed,
        applied_updates: applied,
        stale,
        duration_secs,
    };
    {
        let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
        p.phase = "cancelled".into();
        p.current_publisher = String::new();
        p.finished = true;
        p.final_report = Some(rep.clone());
    }
    rep
}

impl StreamBridgeCore {
    /// A1: init(data_dir) — initializes libsql transport FIRST when Telegram
    /// credentials already exist (K.1), then opens/migrates `streambridge.db`.
    pub fn init(data_dir: &str) -> FfiResult<Self> {
        let _live_build = crate::sqlite_init_order_checkpoint();
        let data_dir = PathBuf::from(data_dir);
        std::fs::create_dir_all(&data_dir)?;
        let cfg_path = data_dir.join("config.toml");
        if !cfg_path.exists() {
            std::fs::write(&cfg_path, DEFAULT_CONFIG)?;
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| FfiError::runtime("E_RUNTIME", format!("tokio runtime: {e}")))?;

        // K.1 ordering (B-7): ALWAYS initialize grammers/libsql BEFORE opening any
        // rusqlite connection — even on first launch when api_id == 0 — so entering
        // Telegram credentials and requesting a code later in the same session never
        // crashes due to delayed libsql initialization after rusqlite.
        // A10: keep K.1 libsql-before-rusqlite init order without blocking
        // consumer startup on a 30s network connect. Live connect runs lazily
        // on the first transport() call.
        #[cfg(feature = "live-telegram")]
        let pre_transport: Option<Arc<mv_telegram::LiveTransport>> = {
            let session_file = load_cfg(&data_dir)
                .map(|c| c.telegram.session_file)
                .unwrap_or_else(|_| "session".to_string());
            let session_path = data_dir.join(&session_file);
            let _ = rt.block_on(async {
                if let Ok(sess) = grammers_session::storages::SqliteSession::open(&session_path).await {
                    crate::mark_libsql_initialized_first();
                    drop(sess);
                }
            });
            None
        };

        {
            let conn = open_db(&data_dir.join("streambridge.db"))?;
            drop(conn);
        }
        Ok(Self {
            data_dir,
            rt,
            discovery: Mutex::new(None),
            next_discovery_id: std::sync::atomic::AtomicU64::new(1),
            settings_mutex: Mutex::new(()),
            #[cfg(feature = "live-telegram")]
            transport: Mutex::new(pre_transport),
            #[cfg(feature = "live-telegram")]
            transport_connect_lock: Mutex::new(()),
            #[cfg(feature = "live-telegram")]
            last_connect_fail: Mutex::new(None),
            serve: Mutex::new(None),
            start_lock: Mutex::new(()),
            bridge: Mutex::new(None),
        })
    }

    pub fn data_dir(&self) -> String {
        self.data_dir.to_string_lossy().into_owned()
    }

    fn conn(&self) -> FfiResult<Connection> {
        open_db(&self.data_dir.join("streambridge.db"))
    }

    fn cfg(&self) -> FfiResult<Config> {
        load_cfg(&self.data_dir)
    }

    // ---------- A2: config ----------

    /// Follow-up2 audit P1.2: every config mutation goes through the settings
    /// lock, an atomic write, and a durable revision bump.
    pub(crate) fn save_config_locked(&self, toml_text: &str) -> FfiResult<()> {
        let _guard = self.settings_mutex.lock().unwrap_or_else(|e| e.into_inner());
        crate::settings_contract::write_config_atomic(&self.data_dir, toml_text)
            .map_err(|e| FfiError::config("E_WRITE", e))?;
        crate::settings_contract::bump_revision(&self.data_dir)
            .map_err(|e| FfiError::config("E_REVISION", e))?;
        Ok(())
    }

    pub fn config_get(&self) -> FfiResult<String> {
        Ok(std::fs::read_to_string(self.data_dir.join("config.toml"))?)
    }

    /// 30.8 audit §10.2/§12.4 (patch 5.5): the EFFECTIVE playback
    /// configuration, so Android can wire Media3 buffering to real settings
    /// (`target_buffer_bytes` was previously a dead knob on the client side).
    pub fn playback_config(&self) -> FfiResult<String> {
        let cfg = self.cfg()?;
        Ok(serde_json::json!({
            "target_buffer_bytes": cfg.playback.target_buffer_bytes,
            "max_concurrent_range_requests": cfg.playback.max_concurrent_range_requests,
            "head_prefetch_records": cfg.playback.head_prefetch_records,
            "session_ttl_hours": cfg.playback.session_ttl_hours,
            "session_idle_timeout_seconds": cfg.playback.session_idle_timeout_seconds,
        })
        .to_string())
    }

    pub fn config_validate(&self, toml_str: &str) -> FfiResult<()> {
        let cfg: Config =
            toml::from_str(toml_str).map_err(|e| FfiError::config("E_PARSE", format!("{e}")))?;
        cfg.validate().map_err(|e| FfiError::config("E_VALIDATE", e))
    }

    /// A2: validate then save (expert raw-editor path); audit P1.2 mechanism.
    pub fn config_save(&self, toml_str: &str) -> FfiResult<()> {
        self.config_validate(toml_str)?;
        self.save_config_locked(toml_str)
    }

    // ---------- A4: telegram (same staged flow as MV-S4; separate session) ----------

    /// P1-5: stop listener and drop cached bridge/transport so credential
    /// changes and logout never keep stale `Arc<LiveTransport>` handles alive.
    pub(crate) fn reset_bridge(&self) {
        let _ = self.serve_stop();
        *self.bridge.lock().unwrap_or_else(|e| e.into_inner()) = None;
        #[cfg(feature = "live-telegram")]
        {
            let _guard = self.transport_connect_lock.lock().unwrap_or_else(|e| e.into_inner());
            *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    #[cfg(feature = "live-telegram")]
    fn transport(&self) -> FfiResult<Arc<mv_telegram::LiveTransport>> {
        self.transport_with_timeout(std::time::Duration::from_secs(30))
    }

    #[cfg(feature = "live-telegram")]
    fn transport_with_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> FfiResult<Arc<mv_telegram::LiveTransport>> {
        if let Some(t) = self.transport.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok(t.clone());
        }
        if let Some(last) = *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) {
            if last.elapsed() < std::time::Duration::from_secs(60) {
                return Err(FfiError::network(
                    "E_CONNECT_BACKOFF",
                    "Telegram unreachable recently — backing off before retrying",
                    true,
                ));
            }
        }
        let _connect_guard = self.transport_connect_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = self.transport.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok(t.clone());
        }
        let cfg = self.cfg()?;
        if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
            return Err(FfiError::config(
                "E_NOT_CONFIGURED",
                "telegram not configured: set api_id/api_hash first",
            ));
        }
        let api_id = i32::try_from(cfg.telegram.api_id)
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(|| FfiError::config("E_CONFIG", "telegram.api_id must be in 1..=2147483647"))?;
        let lc = mv_telegram::LiveConfig {
            governor: Some(std::sync::Arc::new(
                mv_telegram::TelegramGovernor::with_read_admission(
                    mv_telegram::governor::DEFAULT_GLOBAL_UPLOAD_INFLIGHT,
                    mv_telegram::governor::DEFAULT_CHANNEL_UPLOAD_INFLIGHT,
                    cfg.download.read_inflight.max(1),
                ),
            )),
            api_id,
            api_hash: cfg.telegram.api_hash.clone(),
            session_path: self.data_dir.join(&cfg.telegram.session_file),
        };
        let mut t = mv_telegram::LiveTransport::new(lc);
        match self.rt.block_on(async { tokio::time::timeout(timeout, t.connect()).await }) {
            Ok(Ok(())) => {
                *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            Ok(Err(e)) => {
                *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(std::time::Instant::now());
                return Err(FfiError::from(e));
            }
            Err(_) => {
                *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(std::time::Instant::now());
                return Err(FfiError::runtime(
                    "E_CONNECT_TIMEOUT",
                    format!(
                        "Telegram connect timed out ({}s) — check network and try again",
                        timeout.as_secs()
                    ),
                ));
            }
        };
        crate::mark_libsql_initialized_first();
        let arc = Arc::new(t);
        *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = Some(arc.clone());
        Ok(arc)
    }

    #[cfg(not(feature = "live-telegram"))]
    fn transport(&self) -> FfiResult<Arc<dyn mv_telegram::TelegramTransport>> {
        Err(FfiError::runtime(
            "E_FEATURE",
            "telegram network requires the live-telegram build (docs/OPERATIONS.md)",
        ))
    }

    pub fn tg_setup(&self, api_id: i64, api_hash: &str) -> FfiResult<()> {
        let mut cfg = self.cfg()?;
        cfg.telegram.api_id = api_id;
        cfg.telegram.api_hash = api_hash.trim().to_string();
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        self.reset_bridge();
        Ok(())
    }

    pub fn tg_status(&self) -> FfiResult<TgStatus> {
        let cfg = self.cfg()?;
        let configured = cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty();
        // D9: live auth status, never just config presence.
        // A10: bounded probe timeout (8s).
        #[cfg(feature = "live-telegram")]
        let authorized = match self.transport_with_timeout(std::time::Duration::from_secs(8)) {
            Ok(t) => match self.rt.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(8), t.is_authorized()).await
            }) {
                Ok(Ok(auth)) => auth,
                _ => {
                    *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    false
                }
            },
            Err(_) => false,
        };
        #[cfg(not(feature = "live-telegram"))]
        let authorized = false;
        Ok(TgStatus { configured, authorized, session_file: cfg.telegram.session_file.clone() })
    }

    #[cfg(feature = "live-telegram")]
    pub fn tg_request_code(&self, phone: &str) -> FfiResult<()> {
        let normalized = crate::mvcore::normalize_phone(phone);
        if normalized.trim_start_matches('+').len() < 5 {
            return Err(FfiError::usage(
                "E_PHONE",
                "Enter a valid international phone number (for example +15551234567).",
            ));
        }
        let t = self.transport()?;
        match self.rt.block_on(t.begin_login(&normalized)) {
            Ok(()) => Ok(()),
            Err(mv_telegram::TelegramError::Other(_)) => {
                // Clear stale/disconnected SenderPool before propagating so the next attempt reconnects cleanly.
                *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let fresh = self.transport()?;
                self.rt.block_on(fresh.begin_login(&normalized)).map_err(FfiError::from)
            }
            Err(e) => Err(FfiError::from(e)),
        }
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_request_code(&self, _phone: &str) -> FfiResult<()> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    #[cfg(feature = "live-telegram")]
    pub fn tg_sign_in(&self, code: &str) -> FfiResult<LoginStep> {
        let t = self.transport()?;
        let step = self.rt.block_on(t.sign_in_code(code)).map_err(FfiError::from)?;
        Ok(match step {
            mv_telegram::LoginStep::Authenticated => LoginStep::Authenticated,
            mv_telegram::LoginStep::PasswordRequired => LoginStep::PasswordRequired,
        })
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_sign_in(&self, _code: &str) -> FfiResult<LoginStep> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    #[cfg(feature = "live-telegram")]
    pub fn tg_check_password(&self, password: &str) -> FfiResult<()> {
        let t = self.transport()?;
        self.rt.block_on(t.sign_in_password(password)).map_err(FfiError::from)
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_check_password(&self, _password: &str) -> FfiResult<()> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    pub fn tg_logout(&self) -> FfiResult<()> {
        #[cfg(feature = "live-telegram")]
        {
            let taken = self.transport.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(t) = taken {
                self.rt.block_on(t.logout()).map_err(FfiError::from)?;
            }
        }
        self.reset_bridge();
        let cfg = self.cfg()?;
        let _ = std::fs::remove_file(self.data_dir.join(&cfg.telegram.session_file));
        Ok(())
    }

    /// Review 3.0 §5.4: safe credential/session snapshot — no transport
    /// construction, no network round-trip, no secret values.
    pub fn telegram_settings_snapshot(&self) -> FfiResult<TgSettingsSnapshot> {
        let cfg = self.cfg()?;
        let configured = cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty();
        let session_exists = self.data_dir.join(&cfg.telegram.session_file).exists();
        let session_state = if !configured {
            "not_configured"
        } else if session_exists {
            "session_file_present"
        } else {
            "saved_no_session"
        };
        Ok(TgSettingsSnapshot {
            api_id: cfg.telegram.api_id,
            api_hash_configured: !cfg.telegram.api_hash.is_empty(),
            session_file: cfg.telegram.session_file.clone(),
            session_state: session_state.to_string(),
        })
    }

    /// Review 3.0 §5.4: replace credentials; blank hash preserves the secret.
    pub fn tg_update_credentials(&self, api_id: i64, api_hash: Option<&str>) -> FfiResult<()> {
        let mut cfg = self.cfg()?;
        let hash: Option<String> = match api_hash.map(str::trim) {
            Some(h) if !h.is_empty() => Some(h.to_string()),
            _ => None,
        };
        if api_id != 0 {
            cfg.telegram.api_id = api_id;
        }
        if let Some(h) = hash {
            cfg.telegram.api_hash = h;
        }
        if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
            return Err(FfiError::usage(
                "E_NOT_CONFIGURED",
                "api_id and api_hash must both be set (leave the hash field empty to keep the saved one)",
            ));
        }
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        self.reset_bridge();
        Ok(())
    }

    /// Review 3.0 §5.4: explicit credential removal — distinct from sign-out.
    pub fn tg_clear_credentials(&self) -> FfiResult<()> {
        #[cfg(feature = "live-telegram")]
        {
            let taken = self.transport.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(t) = taken {
                // Follow-up2 audit P2.2: a failed logout is reported, not
                // swallowed — sign-out failure means the server session lives.
                self.rt.block_on(t.logout()).map_err(FfiError::from)?;
            }
        }
        self.reset_bridge();
        let cfg = self.cfg()?;
        let session_path = self.data_dir.join(&cfg.telegram.session_file);
        match std::fs::remove_file(&session_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(FfiError::runtime(
                    "E_SESSION_REMOVE",
                    format!("could not remove Telegram session file {}: {e}", session_path.display()),
                ));
            }
        }
        let mut cfg = cfg;
        cfg.telegram.api_id = 0;
        cfg.telegram.api_hash = String::new();
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        Ok(())
    }

    // ---------- A18: publisher import / list / verify / remove ----------

    /// Import a signed bootstrap envelope (paste/QR/file/URL bytes all land
    /// here). Trims both ends and supports base64-encoded envelopes matching
    /// the CLI `unb64` path (B-18).
    pub fn publisher_import(&self, envelope: &[u8]) -> FfiResult<PublisherInfo> {
        let decoded: Vec<u8> = match std::str::from_utf8(envelope) {
            Ok(text) => {
                let t = text.trim();
                mv_protocol::unb64(t).unwrap_or_else(|| t.as_bytes().to_vec())
            }
            Err(_) => {
                let start = envelope.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(envelope.len());
                let end = envelope.iter().rposition(|b| !b.is_ascii_whitespace()).map(|i| i + 1).unwrap_or(start);
                envelope[start..end].to_vec()
            }
        };
        let doc = Bootstrap::verify_from_bytes(&decoded)
            .map_err(|e| FfiError::verification("BAD_SIGNATURE", format!("{e}")))?;
        let conn = self.conn()?;
        map_anyhow(streambridge::sync::accept_bootstrap(&conn, &doc, &decoded))?;
        map_anyhow(streambridge::sync::import_bootstrap(&conn, &doc))?;
        Ok(PublisherInfo {
            publisher_id: doc.publisher_id.clone(),
            display_name: Some(doc.display_name.clone()),
            mode: doc.catalog.mode.clone(),
            status: "imported".into(),
            trust: true,
            last_seq: None,
        })
    }

    pub fn publisher_list(&self) -> FfiResult<Vec<PublisherInfo>> {
        let conn = self.conn()?;
        let mut st = conn.prepare(
            "SELECT publisher_id, display_name, mode, status, trust, last_seq FROM publisher ORDER BY publisher_id",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(PublisherInfo {
                    publisher_id: r.get(0)?,
                    display_name: r.get(1)?,
                    mode: r.get(2)?,
                    status: r.get(3)?,
                    trust: r.get::<_, i64>(4)? != 0,
                    last_seq: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// publisher verify — re-verify the cached envelope (CLI `publisher verify`).
    pub fn publisher_verify(&self, publisher_id: &str) -> FfiResult<PublisherInfo> {
        let conn = self.conn()?;
        let envelope: Vec<u8> = conn
            .query_row(
                "SELECT envelope FROM bootstrap_cache WHERE publisher_id=?1",
                [publisher_id],
                |r| r.get(0),
            )
            .map_err(|_| FfiError::usage("E_NO_PUBLISHER", format!("no publisher '{publisher_id}'")))?;
        let doc = Bootstrap::verify_from_bytes(&envelope)
            .map_err(|e| FfiError::verification("BAD_SIGNATURE", format!("{e}")))?;
        Ok(PublisherInfo {
            publisher_id: doc.publisher_id.clone(),
            display_name: Some(doc.display_name.clone()),
            mode: doc.catalog.mode.clone(),
            status: "verified".into(),
            trust: true,
            last_seq: None,
        })
    }

    pub fn publisher_remove(&self, publisher_id: &str) -> FfiResult<()> {
        let conn = self.conn()?;
        conn.execute("DELETE FROM publisher WHERE publisher_id=?1", [publisher_id])?;
        conn.execute("DELETE FROM bootstrap_cache WHERE publisher_id=?1", [publisher_id])?;
        conn.execute("DELETE FROM catalog_entry WHERE publisher_id=?1", [publisher_id])?;
        conn.execute("DELETE FROM channel_membership WHERE publisher_id=?1", [publisher_id])?;
        Ok(())
    }

    /// Review 3.0 §7.2: Publisher Details (`Publisher Show` parity) — one
    /// typed record with catalog count, allowlist membership and last sync.
    pub fn publisher_show(&self, publisher_id: &str) -> FfiResult<PublisherDetailDto> {
        let conn = self.conn()?;
        let cfg = self.cfg()?;
        let base: PublisherInfo = conn
            .query_row(
                "SELECT publisher_id, display_name, mode, status, trust, last_seq \
                 FROM publisher WHERE publisher_id=?1",
                [publisher_id],
                |r| {
                    Ok(PublisherInfo {
                        publisher_id: r.get(0)?,
                        display_name: r.get(1)?,
                        mode: r.get(2)?,
                        status: r.get(3)?,
                        trust: r.get::<_, i64>(4)? != 0,
                        last_seq: r.get(5)?,
                    })
                },
            )
            .map_err(|_| FfiError::usage("E_NO_PUBLISHER", format!("no publisher '{publisher_id}'")))?;
        let catalog_titles: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM catalog_entry WHERE publisher_id=?1",
                [publisher_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let last_sync_at: Option<String> = conn
            .query_row(
                "SELECT fetched_at FROM bootstrap_cache WHERE publisher_id=?1",
                [publisher_id],
                |r| r.get(0),
            )
            .ok();
        let allowlisted = match cfg.discovery.accept_publishers.as_str() {
            "allowlist" => cfg
                .discovery
                .allowlist
                .iter()
                .any(|a| a.trim().eq_ignore_ascii_case(publisher_id)),
            _ => true,
        };
        Ok(PublisherDetailDto {
            publisher_id: base.publisher_id,
            display_name: base.display_name,
            mode: base.mode,
            status: base.status,
            trust: base.trust,
            last_seq: base.last_seq,
            catalog_titles,
            last_sync_at,
            allowlisted,
        })
    }

    /// Review 3.0 §7.2: sync ONE publisher (`sync --publisher` parity) —
    /// same engine path as the global cycle, restricted to one bootstrap.
    pub fn sync_publisher(&self, publisher_id: &str) -> FfiResult<SyncReport> {
        let start = std::time::Instant::now();
        let _cfg = self.cfg()?;
        let conn = self.conn()?;
        let pubs = self.stored_publishers(&conn)?;
        let target: Vec<Bootstrap> = pubs
            .into_iter()
            .filter(|b| b.publisher_id == publisher_id)
            .collect();
        if target.is_empty() {
            return Err(FfiError::usage("E_NO_PUBLISHER", format!("no publisher '{publisher_id}'")));
        }
        let t: Arc<dyn mv_telegram::TelegramTransport> = self.transport()?;
        let (applied, failed) = self
            .rt
            .block_on(streambridge::sync::sync_publishers_parallel(
                &target,
                t,
                &conn,
                1,
                CancellationToken::new(),
            ))
            .map_err(|e| FfiError::runtime("E_SYNC", format!("{e}")))?;
        Ok(SyncReport {
            phase: "done".into(),
            lines: vec![format!("synced {} — {applied} metadata update(s) applied", publisher_id)],
            records_seen: 0,
            accepted: 0,
            rejected: Vec::new(),
            publishers_failed: failed,
            applied_updates: applied,
            stale: Vec::new(),
            duration_secs: start.elapsed().as_secs_f64(),
        })
    }

    /// Follow-up audit §6.1: EXPLICIT secret action for the LAN token —
    /// secrets are never part of the generic settings patch. Blank clears.
    pub fn lan_set_token(&self, token: &str) -> FfiResult<()> {
        let mut cfg = self.cfg()?;
        cfg.network.lan_token = token.trim().to_string();
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)
    }

    /// Follow-up2 30.3: Nostr relay topology options (app vs user).
    /// StreamBridge shards come from the fabric shard index by default;
    /// the user chooses the ROOT relays (and shard count).
    pub fn nostr_relay_options(&self) -> FfiResult<NostrRelayOptionsDto> {
        let cfg = self.cfg()?;
        let user_roots = cfg.nostr.root_relays.clone();
        let mode = if user_roots.is_empty() { "app" } else { "user" };
        Ok(NostrRelayOptionsDto {
            enabled: cfg.nostr.enabled,
            mode: mode.into(),
            app_root_relays: crate::mvcore::default_root_relays(),
            app_relay_pool: Vec::new(), // SB: shard sets come from the fabric index
            user_root_relays: user_roots,
            user_relay_pool: Vec::new(),
            shard_count: cfg.nostr.shard_count,
            relays_per_shard: 0,
            write_quorum_root: 0,
            write_quorum_shard: 0,
        })
    }

    /// Follow-up2 30.3 / 30.4: mode "app" restores built-in root relays; mode
    /// "user" persists validated & normalized user root relays. Shards keep
    /// coming from the fabric shard index (§8.7.4) unless pinned via the
    /// expert raw editor.
    pub fn nostr_relay_update(
        &self,
        mode: &str,
        enabled: bool,
        root_relays: &[String],
        _relay_pool: &[String],
        _replace_pool: bool,
    ) -> FfiResult<NostrRelayOptionsDto> {
        let mut cfg = self.cfg()?;
        match mode {
            "app" => cfg.nostr.root_relays = Vec::new(),
            "user" => {
                if root_relays.is_empty() {
                    return Err(FfiError::usage(
                        "E_RELAYS",
                        "user mode needs at least one root relay (wss://…)",
                    ));
                }
                let norm_roots =
                    crate::settings_contract::validate_and_normalize_relay_list(root_relays, "root relays")
                        .map_err(|e| FfiError::usage("E_RELAYS", e))?;
                cfg.nostr.root_relays = norm_roots;
            }
            other => {
                return Err(FfiError::usage(
                    "E_MODE",
                    format!("mode must be 'app' or 'user', got '{other}'"),
                ));
            }
        }
        cfg.nostr.enabled = enabled;
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        self.nostr_relay_options()
    }

    /// Review 3.0 §7.2 + audit §6.3: Nostr discovery status (relay pool /
    /// operator + persisted last-cycle counters).
    pub fn nostr_status_detail(&self) -> FfiResult<SbNostrStatusDto> {
        let cfg = self.cfg()?;
        let conn = self.conn()?;
        let last_records_seen = discovery_kv_get(&conn, "last_nostr_records_seen")
            .and_then(|v| v.parse::<i64>().ok());
        let last_finished = discovery_kv_get(&conn, "last_discovery_finished");
        Ok(SbNostrStatusDto {
            enabled: cfg.nostr.enabled,
            root_relays: cfg.nostr.root_relays.clone(),
            trusted_operator: (!cfg.nostr.trusted_operator.is_empty())
                .then(|| cfg.nostr.trusted_operator.clone()),
            last_records_seen,
            last_finished,
        })
    }

    /// Review 3.0 §7.2 + audit §6.3: directory status for StreamBridge.
    /// Last-scan time/records are persisted per source; the local imported
    /// publisher count is labeled separately from directory records.
    pub fn directory_status(&self) -> FfiResult<SbDirectoryStatusDto> {
        let cfg = self.cfg()?;
        let conn = self.conn()?;
        let local_imported: i64 = conn
            .query_row("SELECT COUNT(*) FROM publisher", [], |r| r.get(0))
            .unwrap_or(0);
        let scanned = discovery_kv_get(&conn, "directory_records_scanned")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(-1);
        Ok(SbDirectoryStatusDto {
            enabled: cfg.directory.enabled,
            channel: cfg.directory.channel.clone(),
            last_refresh: discovery_kv_get(&conn, "last_directory_scan"),
            directory_records_scanned: scanned,
            local_imported_publishers: local_imported,
        })
    }

    /// Review 3.0 §10.4: aggregate snapshot for home/settings summaries.
    pub fn home_snapshot(&self) -> FfiResult<SbHomeSnapshotDto> {
        let conn = self.conn()?;
        let publisher_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM publisher", [], |r| r.get(0))
            .unwrap_or(0);
        let trusted: i64 = conn
            .query_row("SELECT COUNT(*) FROM publisher WHERE trust=1", [], |r| r.get(0))
            .unwrap_or(0);
        let catalog_titles: i64 = conn
            .query_row("SELECT COUNT(*) FROM catalog_entry", [], |r| r.get(0))
            .unwrap_or(0);
        let st = self.serve_status();
        Ok(SbHomeSnapshotDto {
            publisher_count: publisher_count.max(0) as usize,
            trusted_publishers: trusted.max(0) as usize,
            catalog_titles,
            serve_running: st.running,
            stremio_url: st.stremio_url,
        })
    }

    // ---------- A19: discovery + sync (L6 report struct) ----------
    // Follow-up audit §2: the discovery engine is now INCREMENTAL and
    // observable. One engine function updates a shared progress snapshot
    // after every committed publisher batch; `discover_now` runs it to
    // completion (CLI semantics) while `discover_start`/`discover_status`/
    // `discover_cancel` expose it as a long-running operation for Android.

    fn discovery_progress_snapshot(
        prog: &DiscoveryProgress,
    ) -> DiscoveryProgressDto {
        DiscoveryProgressDto {
            operation_id: prog.id,
            phase: prog.phase.clone(),
            total_publishers: prog.total_publishers,
            completed_publishers: prog.completed_publishers,
            current_publisher: prog.current_publisher.clone(),
            records_seen: prog.records_seen,
            accepted: prog.accepted,
            applied_updates: prog.applied_updates,
            publishers_failed: prog.publishers_failed,
            stale: prog.stale,
            last_error: prog.last_error.clone(),
            finished: prog.finished,
            publishers_changed: prog.publishers_changed,
            cancelling: prog.cancel_requested && !prog.finished,
            final_report: prog.final_report.clone(),
        }
    }

    fn new_discovery_runtime(&self) -> Arc<DiscoveryRuntime> {
        let id = self.next_discovery_id.fetch_add(1, Ordering::Relaxed);
        let progress = Arc::new(Mutex::new(DiscoveryProgress {
            id,
            phase: "idle".into(),
            publishers_changed: false,
            cancel_requested: false,
            total_publishers: 0,
            completed_publishers: 0,
            current_publisher: String::new(),
            records_seen: 0,
            accepted: 0,
            applied_updates: 0,
            publishers_failed: 0,
            stale: 0,
            last_error: None,
            finished: false,
            final_report: None,
        }));
        Arc::new(DiscoveryRuntime { progress, cancel: CancellationToken::new() })
    }

    /// Starts the global incremental discovery operation. Single-flight: if
    /// an operation is already running, returns its id with `started=false`
    /// so the UI can focus the existing run instead of starting a second
    /// network scan (follow-up audit §2 / §8.3).
    pub fn discover_start(&self) -> FfiResult<DiscoverStartDto> {
        // Follow-up2 audit P1.2: the ACTIVE check, runtime reservation and
        // installation happen under ONE mutex (no check-then-set race). The
        // runtime is installed in phase "starting" BEFORE slow setup, so
        // concurrent callers observe it; on setup failure it is finalized and
        // REMOVED (never a zombie active operation).
        let (runtime, reused) = {
            let mut guard = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(active) = guard.as_ref() {
                let p = active.progress.lock().unwrap_or_else(|e| e.into_inner());
                if !p.finished {
                    drop(p);
                    let id = active.progress.lock().unwrap_or_else(|e| e.into_inner()).id;
                    return Ok(DiscoverStartDto { operation_id: id, started: false });
                }
            }
            let rt = self.new_discovery_runtime();
            rt.progress.lock().unwrap_or_else(|e| e.into_inner()).phase = "starting".into();
            *guard = Some(rt.clone());
            (rt, false)
        };
        if reused {
            unreachable!()
        }
        let cfg = match self.cfg() {
            Ok(c) => c,
            Err(e) => {
                let mut p = runtime.progress.lock().unwrap_or_else(|e| e.into_inner());
                p.phase = "failed".into();
                p.last_error = Some(format!("{e}"));
                p.finished = true;
                drop(p);
                *self.discovery.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Err(e);
            }
        };
        let conn = match self.conn() {
            Ok(c) => c,
            Err(e) => {
                let mut p = runtime.progress.lock().unwrap_or_else(|e| e.into_inner());
                p.phase = "failed".into();
                p.last_error = Some(format!("{e}"));
                p.finished = true;
                drop(p);
                *self.discovery.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Err(e);
            }
        };
        // Build the transport BEFORE spawning so a connect failure surfaces
        // immediately to the caller (fail-fast, not a zombie operation).
        #[cfg(feature = "live-telegram")]
        let t: Option<Arc<dyn mv_telegram::TelegramTransport>> = match self.transport() {
            Ok(t) => Some(t.clone()),
            Err(e) => {
                // Finalize + remove the reservation (audit P1.3 zombie rule).
                let mut p = runtime.progress.lock().unwrap_or_else(|e| e.into_inner());
                p.phase = "failed".into();
                p.last_error = Some(format!("{e}"));
                p.finished = true;
                drop(p);
                *self.discovery.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Err(e);
            }
        };
        #[cfg(not(feature = "live-telegram"))]
        let t: Option<Arc<dyn mv_telegram::TelegramTransport>> = None;
        let progress = Arc::clone(&runtime.progress);
        let cancel = runtime.cancel.clone();
        // rusqlite's Connection is Send but NOT Sync, so the engine cannot be
        // a `Send` future on the multi-thread runtime (it holds &conn across
        // awaits). Run it on a dedicated OS thread with its own single-thread
        // runtime — a FOREGROUND process-lifetime operation by design
        // (follow-up2 audit P1.7: this is NOT a durable Android background
        // job; process death ends it and the UI restarts it explicitly).
        std::thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let local = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| anyhow::anyhow!("runtime: {e}"))?;
                local.block_on(streambridge_discovery_engine(cfg, conn, t, progress.clone(), cancel))
            }));
            match outcome {
                Ok(Ok(_)) => { /* engine finalized the snapshot itself */ }
                Ok(Err(e)) => {
                    // Follow-up2 audit P1.1: EVERY early-return error path
                    // reaches a terminal state — the UI never hangs on
                    // "Checking…" forever.
                    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                    p.phase = "failed".into();
                    p.current_publisher = String::new();
                    p.last_error = Some(format!("{e}"));
                    p.finished = true;
                }
                Err(_) => {
                    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                    p.phase = "failed".into();
                    p.current_publisher = String::new();
                    p.last_error = Some("discovery worker panicked".to_string());
                    p.finished = true;
                }
            }
        });
        let id = runtime.progress.lock().unwrap_or_else(|e| e.into_inner()).id;
        Ok(DiscoverStartDto { operation_id: id, started: true })
    }

    /// Typed progress snapshot for a discovery operation. `operation_id = 0`
    /// returns the most recent operation (finished or running).
    pub fn discover_status(&self, operation_id: u64) -> FfiResult<DiscoveryProgressDto> {
        let guard = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = guard
            .as_ref()
            .ok_or_else(|| FfiError::usage("E_NO_OPERATION", "no discovery operation has run"))?;
        let prog = runtime.progress.lock().unwrap_or_else(|e| e.into_inner());
        if operation_id != 0 && prog.id != operation_id {
            return Err(FfiError::usage(
                "E_NO_OPERATION",
                format!("unknown discovery operation {operation_id}"),
            ));
        }
        Ok(Self::discovery_progress_snapshot(&prog))
    }

    /// Requests cancellation of the active discovery operation. The engine
    /// checks between publisher batches; the already-committed batches stay.
    pub fn discover_cancel(&self, operation_id: u64) -> FfiResult<bool> {
        let guard = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = guard
            .as_ref()
            .ok_or_else(|| FfiError::usage("E_NO_OPERATION", "no discovery operation has run"))?;
        let id = runtime.progress.lock().unwrap_or_else(|e| e.into_inner()).id;
        if operation_id != 0 && id != operation_id {
            return Err(FfiError::usage(
                "E_NO_OPERATION",
                format!("unknown discovery operation {operation_id}"),
            ));
        }
        runtime.cancel.cancel();
        runtime.progress.lock().unwrap_or_else(|e| e.into_inner()).cancel_requested = true;
        Ok(true)
    }

    /// One merged discovery cycle run to completion (CLI semantics). Uses the
    /// SAME incremental engine; a top-level failure is now PROPAGATED
    /// (follow-up audit §2.6) instead of being swallowed into a normal
    /// "done" report.
    pub fn discover_now(&self) -> FfiResult<SyncReport> {
        // Follow-up2 audit P1.3: the synchronous CLI-parity entry point goes
        // through the SAME operation manager — it never overwrites an active
        // run and never leaves a zombie runtime behind.
        {
            let guard = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(active) = guard.as_ref() {
                if !active.progress.lock().unwrap_or_else(|e| e.into_inner()).finished {
                    return Err(FfiError::usage(
                        "E_BUSY",
                        "a discovery operation is already running; poll discover_status or cancel it first",
                    ));
                }
            }
        }
        let cfg = self.cfg()?;
        let conn = self.conn()?;
        let runtime = self.new_discovery_runtime();
        runtime.progress.lock().unwrap_or_else(|e| e.into_inner()).phase = "starting".into();
        #[cfg(feature = "live-telegram")]
        let t: Option<Arc<dyn mv_telegram::TelegramTransport>> = match self.transport() {
            Ok(t) => Some(t.clone()),
            Err(e) => return Err(e), // nothing installed yet — no zombie
        };
        #[cfg(not(feature = "live-telegram"))]
        let t: Option<Arc<dyn mv_telegram::TelegramTransport>> = None;
        *self.discovery.lock().unwrap_or_else(|e| e.into_inner()) = Some(runtime.clone());
        let progress = Arc::clone(&runtime.progress);
        let cancel = runtime.cancel.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.rt.block_on(streambridge_discovery_engine(cfg, conn, t, progress.clone(), cancel))
        }));
        match result {
            Ok(Ok(report)) => {
                if report.phase == "failed" {
                    let detail = report
                        .lines
                        .iter()
                        .find(|l| l.contains("failed") || l.contains("error"))
                        .cloned()
                        .unwrap_or_else(|| "discovery failed".into());
                    return Err(FfiError::runtime("E_SYNC", detail));
                }
                Ok(report)
            }
            Ok(Err(e)) => {
                let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                p.phase = "failed".into();
                p.last_error = Some(format!("{e}"));
                p.finished = true;
                Err(FfiError::runtime("E_SYNC", format!("{e}")))
            }
            Err(_) => {
                let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                p.phase = "failed".into();
                p.last_error = Some("discovery worker panicked".to_string());
                p.finished = true;
                Err(FfiError::runtime("E_SYNC", "discovery worker panicked"))
            }
        }
    }

    fn stored_publishers(&self, conn: &Connection) -> FfiResult<Vec<Bootstrap>> {
        let mut st = conn
            .prepare("SELECT envelope FROM bootstrap_cache ORDER BY publisher_id")
            .map_err(FfiError::from)?;
        let rows = st
            .query_map([], |r| r.get::<_, Vec<u8>>(0))
            .map_err(FfiError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(FfiError::from)?;
        Ok(rows
            .into_iter()
            .filter_map(|b| Bootstrap::verify_from_bytes(&b).ok())
            .collect())
    }

    // ---------- BridgeCore access (lazy; transport-first ordering) ----------

    fn bridge(&self) -> FfiResult<Arc<BridgeCore>> {
        if let Some(c) = self.bridge.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok(c.clone());
        }
        let cfg = self.cfg()?;
        #[cfg(feature = "live-telegram")]
        let c = {
            let t = self.transport()?;
            let mut core = BridgeCore::new(cfg.clone(), self.data_dir.join("streambridge.db"))
                .map_err(FfiError::from)?;
            core.transport = Some(t);
            Arc::new(core)
        };
        #[cfg(not(feature = "live-telegram"))]
        let c = Arc::new(
            BridgeCore::new(cfg.clone(), self.data_dir.join("streambridge.db"))
                .map_err(FfiError::from)?,
        );
        let mut guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            return Ok(existing.clone());
        }
        *guard = Some(c.clone());
        Ok(c)
    }

    // ---------- A20: serve start/stop/status (L7) ----------

    /// serve_start — acquires BridgeCore BEFORE locking `self.serve` so
    /// `serve_status()` never blocks during transport init (B-6).
    ///
    /// 30.8 audit §9 (patch 3.4/3.5): a stored handle whose task is DEAD is
    /// removed and a fresh listener is bound — the old code returned the
    /// stale `running=false` status forever, so an unexpected Axum task exit
    /// permanently bricked auto-restart. The Axum exit reason is captured
    /// (not discarded) and surfaced through diagnostics.
    pub fn serve_start(&self, port_override: Option<u16>) -> FfiResult<ServeStatus> {
        // C1: serialize concurrent serve_start calls across check, bind, and install.
        let _start = self.start_lock.lock().unwrap_or_else(|e| e.into_inner());
        // 30.8 audit §9: drop any STALE handle (task exited) instead of
        // returning its dead status — restart must rebind a live listener.
        {
            let mut guard = self.serve.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = guard.as_ref() {
                if !h.task_alive.load(std::sync::atomic::Ordering::Relaxed) {
                    tracing::warn!("serve_start: dropping dead serve handle (port {})", h.port);
                    *guard = None;
                }
            }
            if let Some(h) = guard.as_ref() {
                return Ok(self.serve_status_inner(h));
            }
        }
        let cfg = self.cfg()?;
        let port = port_override.unwrap_or(cfg.network.port);
        let bind = cfg.network.bind.clone();
        let core = self.bridge()?;
        let addon_id = cfg.stremio.addon_id.clone();
        let advertise = cfg.network.advertise_host.clone();
        let bind_addr = if cfg.network.bind_ipv6 && bind.contains(':') {
            format!("[{bind}]:{port}")
        } else {
            format!("{bind}:{port}")
        };
        let listener = self
            .rt
            .block_on(tokio::net::TcpListener::bind(&bind_addr))
            .map_err(|e| FfiError::runtime("E_BIND", format!("bind {bind_addr}: {e}")))?;

        let mut guard = self.serve.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = guard.as_ref() {
            return Ok(self.serve_status_inner(h));
        }
        let shutdown = CancellationToken::new();
        let cold_start = std::time::Duration::from_secs(cfg.download.timeout_seconds.max(1));
        let deadlines = mv_http::StreamingDeadlines {
            cold_start,
            mid_stream_idle: std::time::Duration::from_secs(60),
        };
        let lan_token = if cfg.network.lan && !cfg.network.lan_token.trim().is_empty() {
            Some(cfg.network.lan_token.clone())
        } else {
            None
        };
        let router = mv_http::router_with_config(
            core,
            addon_id,
            advertise,
            port,
            deadlines,
            cfg.playback.max_concurrent_range_requests.max(1),
            lan_token,
        );
        let tok = shutdown.clone();
        let task_alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let alive_for_task = task_alive.clone();
        // 30.8 audit §9 (patch 3.5): capture the axum::serve exit reason for
        // diagnostics instead of discarding it.
        let last_error: std::sync::Arc<std::sync::Mutex<Option<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let err_slot = last_error.clone();
        self.rt.spawn(async move {
            let res = axum::serve(listener, router)
                .with_graceful_shutdown(async move { tok.cancelled().await })
                .await;
            // any exit — error, panic-adjacent return or graceful shutdown —
            // must flip liveness so status stops reporting running=true
            alive_for_task.store(false, std::sync::atomic::Ordering::Relaxed);
            if let Err(e) = &res {
                if let Ok(mut slot) = err_slot.lock() {
                    *slot = Some(format!("{e}"));
                }
            }
        });
        let h = ServeHandle { shutdown, bind, port, task_alive };
        let st = self.serve_status_inner(&h);
        *guard = Some(h);
        Ok(st)
    }

    pub fn serve_stop(&self) -> FfiResult<()> {
        // 30.8 audit (playback-failure RCA §3): stop the LISTENER but keep
        // the BridgeCore. The old code dropped the entire core here (FGS
        // `onTimeout` calls serve_stop), destroying every live session token
        // and playback engine — in-flight players then got 404s and entered
        // remint/restart-from-zero cycles. Sessions/engines survive a
        // listener stop; a fresh serve_start rebinds and the same tokens
        // keep working.
        if let Some(h) = self.serve.lock().unwrap_or_else(|e| e.into_inner()).take() {
            h.shutdown.cancel();
        }
        Ok(())
    }

    fn serve_status_inner(&self, h: &ServeHandle) -> ServeStatus {
        let cfg = self.cfg().ok();
        let lan = cfg.as_ref().map(|c| c.network.lan).unwrap_or(false);
        let advertise = cfg
            .as_ref()
            .map(|c| c.network.advertise_host.clone())
            .unwrap_or_else(|| "127.0.0.1".into());
        // Playback-audit P1: running = handle exists AND the serve task is
        // still alive (the old code reported running=true unconditionally).
        let running = h
            .task_alive
            .load(std::sync::atomic::Ordering::Relaxed);
        ServeStatus {
            running,
            bind: h.bind.clone(),
            port: h.port,
            stremio_url: format!("http://{advertise}:{}/stremio/manifest.json", h.port),
            lan,
        }
    }

    pub fn serve_status(&self) -> ServeStatus {
        match self.serve.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(h) => self.serve_status_inner(h),
            None => {
                let cfg = self.cfg().ok();
                let port = cfg.as_ref().map(|c| c.network.port).unwrap_or(9750);
                let advertise = cfg
                    .as_ref()
                    .map(|c| c.network.advertise_host.clone())
                    .unwrap_or_else(|| "127.0.0.1".into());
                ServeStatus {
                    running: false,
                    bind: cfg.as_ref().map(|c| c.network.bind.clone()).unwrap_or_else(|| "127.0.0.1".into()),
                    port,
                    stremio_url: format!("http://{advertise}:{port}/stremio/manifest.json"),
                    lan: cfg.as_ref().map(|c| c.network.lan).unwrap_or(false),
                }
            }
        }
    }

    /// stremio test — endpoint + CORS self-check (exact CLI behavior).
    pub fn stremio_test(&self) -> FfiResult<Vec<String>> {
        let cfg = self.cfg()?;
        let core = self.bridge()?;
        self.rt
            .block_on(streambridge::serve::self_test(core, &cfg))
            .map(|_| vec!["stremio test: all endpoints OK".to_string()])
            .map_err(FfiError::from)
    }

    // ---------- A21: catalog ----------

    pub fn catalog_list(&self, kind: &str, skip: usize) -> FfiResult<Vec<CatalogRowDto>> {
        let conn = self.conn()?;
        let mut st = conn.prepare(
            "SELECT title_id, release_id, publisher_id, kind, primary_title, year, resolution, codec, hdr, size, season, episode \
             FROM catalog_entry WHERE status='active' AND kind=?1 \
             ORDER BY primary_title, year LIMIT 100 OFFSET ?2",
        )?;
        let rows = st
            .query_map(rusqlite::params![kind, skip as i64], |r| {
                Ok(CatalogRowDto {
                    title_id: r.get(0)?,
                    release_id: r.get(1)?,
                    publisher_id: r.get(2)?,
                    kind: r.get(3)?,
                    primary_title: r.get(4)?,
                    year: r.get(5)?,
                    resolution: r.get(6)?,
                    codec: r.get(7)?,
                    hdr: r.get(8)?,
                    size: r.get::<_, i64>(9)? as u64,
                    season: r.get(10)?,
                    episode: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Follow-up2 audit §5 P1.1/P1.2 / 30.4: title-centric Library page.
    /// Delegates to `catalog_titles_page` with an empty search query.
    pub fn catalog_titles(&self, kind: &str, skip: usize) -> FfiResult<Vec<CatalogTitleDto>> {
        Ok(self.catalog_titles_page(kind, skip, "", "title")?.rows)
    }

    /// 30.4 audit: paged, kind-aware title catalog query with:
    /// - parameterized `LOWER(...) LIKE ?` search filtering when `query` is non-empty
    /// - real `is_hdr` aggregate
    /// - distinct `(season, episode)` count
    /// - resolution rank ordering (4320/8k -> 2160/4k/uhd -> 1440/2k -> 1080/fhd -> 720/hd -> 576 -> 480/sd -> 360)
    /// - deterministic canonical `primary_title` / `year` selection (instead of lexical `MAX`)
    /// - bounded poster hydration (`ROW_NUMBER() OVER (PARTITION BY ce.title_id ...)=1`)
    /// - accurate `has_more` and `total_matching`.
    pub fn catalog_titles_page(
        &self,
        kind: &str,
        skip: usize,
        query: &str,
        sort: &str,
    ) -> FfiResult<CatalogTitlePageDto> {
        fn resolution_rank_sql(col: &str) -> String {
            format!(
                "CASE \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%4320%' OR LOWER(COALESCE({col}, '')) LIKE '%8k%' THEN 80 \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%2160%' OR LOWER(COALESCE({col}, '')) LIKE '%4k%' OR LOWER(COALESCE({col}, '')) LIKE '%uhd%' THEN 70 \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%1440%' OR LOWER(COALESCE({col}, '')) LIKE '%2k%' THEN 60 \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%1080%' OR LOWER(COALESCE({col}, '')) LIKE '%fhd%' THEN 50 \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%720%' OR LOWER(COALESCE({col}, '')) LIKE '%hd%' THEN 40 \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%576%' THEN 30 \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%480%' OR LOWER(COALESCE({col}, '')) LIKE '%sd%' THEN 20 \
                     WHEN LOWER(COALESCE({col}, '')) LIKE '%360%' THEN 10 \
                     ELSE 0 END"
            )
        }

        let conn = self.conn()?;
        let page_limit: usize = 100;
        let q_trim = query.trim();
        let has_query = !q_trim.is_empty();
        let like_pat = mv_store::like_contains_pattern(q_trim);
        let fts_query = has_query.then(|| mv_store::fts_prefix_query(q_trim)).flatten();

        let res_rank_ce = resolution_rank_sql("ce.resolution");
        let res_rank_c2 = resolution_rank_sql("c2.resolution");

        // Canonical title/year expressions (deterministic across multi-copy series).
        let canon_title = "(SELECT c0.primary_title FROM catalog_entry c0 \
            WHERE c0.title_id = ce.title_id AND c0.status='active' AND c0.kind=?1 \
            ORDER BY c0.season IS NOT NULL, c0.season, c0.episode, c0.release_id LIMIT 1)";
        let canon_year = "(SELECT c1.year FROM catalog_entry c1 \
            WHERE c1.title_id = ce.title_id AND c1.status='active' AND c1.kind=?1 AND c1.year IS NOT NULL \
            ORDER BY c1.season IS NOT NULL, c1.season, c1.episode, c1.release_id LIMIT 1)";

        // Global SQL sort applied BEFORE pagination with deterministic title_id tie-breaker.
        // Quality contract: numeric resolution rank DESC first (8K > 4K > 1440p > 1080p > 720p),
        // then HDR DESC as tie-breaker, then canonical title ASC, then title_id ASC.
        let order_clause = match sort.trim().to_lowercase().as_str() {
            "year" => format!(
                "ORDER BY {canon_year} IS NULL ASC, {canon_year} DESC, {canon_title} COLLATE NOCASE ASC, ce.title_id ASC"
            ),
            "quality" => format!(
                "ORDER BY MAX({res_rank_ce}) DESC, \
                 MAX(CASE WHEN ce.hdr IS NOT NULL AND TRIM(ce.hdr) != '' THEN 1 ELSE 0 END) DESC, \
                 {canon_title} COLLATE NOCASE ASC, ce.title_id ASC"
            ),
            "size" => format!(
                "ORDER BY COALESCE(SUM(ce.size), 0) DESC, {canon_title} COLLATE NOCASE ASC, ce.title_id ASC"
            ),
            "publisher" => format!(
                "ORDER BY COUNT(DISTINCT ce.publisher_id) DESC, {canon_title} COLLATE NOCASE ASC, ce.title_id ASC"
            ),
            _ => format!("ORDER BY {canon_title} COLLATE NOCASE ASC, ce.title_id ASC"),
        };

        let like_branch_sql = "\
            SELECT DISTINCT e.title_id \
            FROM catalog_entry e \
            WHERE e.status='active' AND e.kind=?1 AND ( \
                LOWER(e.search_blob) LIKE ?{like_idx} ESCAPE '\\' \
                OR LOWER(COALESCE(e.primary_title, '')) LIKE ?{like_idx} ESCAPE '\\' \
                OR LOWER(COALESCE(e.external_ids, '')) LIKE ?{like_idx} ESCAPE '\\' \
            )";

        let use_fts = if let Some(ref fq) = fts_query {
            // Confirm FTS5 table accepts the sanitized query before building the main CTE.
            matches!(
                conn.query_row(
                    "SELECT 1 FROM catalog_fts WHERE catalog_fts MATCH ?1 LIMIT 1",
                    rusqlite::params![fq],
                    |_| Ok(()),
                ),
                Ok(()) | Err(rusqlite::Error::QueryReturnedNoRows)
            )
        } else {
            false
        };

        let (cte_sql, join_sql, limit_idx, offset_idx) = if !has_query {
            (String::new(), String::new(), 2usize, 3usize)
        } else if use_fts {
            let like_branch = like_branch_sql.replace("{like_idx}", "3");
            (
                format!(
                    "WITH matched_titles AS ( \
                        SELECT DISTINCT e.title_id \
                        FROM catalog_entry e \
                        JOIN catalog_fts_map m ON m.publisher_id = e.publisher_id AND m.release_id = e.release_id \
                        JOIN catalog_fts f ON f.rowid = m.fts_rowid \
                        WHERE catalog_fts MATCH ?2 AND e.status='active' AND e.kind=?1 \
                        UNION \
                        {like_branch} \
                    ) "
                ),
                "JOIN matched_titles mt ON mt.title_id = ce.title_id ".to_string(),
                4usize,
                5usize,
            )
        } else {
            let like_branch = like_branch_sql.replace("{like_idx}", "2");
            (
                format!("WITH matched_titles AS ( {like_branch} ) "),
                "JOIN matched_titles mt ON mt.title_id = ce.title_id ".to_string(),
                3usize,
                4usize,
            )
        };

        let count_sql = if !has_query {
            "SELECT COUNT(DISTINCT title_id) FROM catalog_entry WHERE status='active' AND kind=?1".to_string()
        } else {
            format!("{cte_sql}SELECT COUNT(*) FROM matched_titles")
        };

        let total_matching: i64 = if !has_query {
            conn.query_row(&count_sql, rusqlite::params![kind], |r| r.get(0))?
        } else if use_fts {
            let fq = fts_query.as_deref().unwrap_or("");
            conn.query_row(&count_sql, rusqlite::params![kind, fq, &like_pat], |r| r.get(0))?
        } else {
            conn.query_row(&count_sql, rusqlite::params![kind, &like_pat], |r| r.get(0))?
        };

        let sql = format!(
            "{cte_sql}\
             SELECT \
                ce.title_id, \
                {canon_title}, \
                {canon_year}, \
                COUNT(*), \
                COUNT(DISTINCT ce.publisher_id), \
                COUNT(DISTINCT CASE WHEN ce.season IS NOT NULL AND ce.episode IS NOT NULL \
                      THEN ce.season || ':' || ce.episode END), \
                COALESCE(SUM(ce.size), 0), \
                COALESCE((SELECT c2.resolution FROM catalog_entry c2 \
                 WHERE c2.title_id = ce.title_id AND c2.status='active' AND c2.kind=?1 \
                   AND c2.resolution IS NOT NULL AND TRIM(c2.resolution) != '' \
                 ORDER BY {res_rank_c2} DESC, \
                          CASE WHEN c2.hdr IS NOT NULL AND TRIM(c2.hdr) != '' THEN 1 ELSE 0 END DESC, \
                          c2.size DESC, c2.release_id ASC LIMIT 1), ''), \
                MAX(CASE WHEN ce.hdr IS NOT NULL AND TRIM(ce.hdr) != '' THEN 1 ELSE 0 END) \
             FROM catalog_entry ce \
             {join_sql}\
             WHERE ce.status='active' AND ce.kind=?1 \
             GROUP BY ce.title_id \
             {order_clause} \
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        struct Agg {
            title_id: String,
            primary_title: String,
            year: Option<i64>,
            release_count: u64,
            publisher_count: u64,
            episode_count: u64,
            total_size: u64,
            best_res: String,
            is_hdr: bool,
        }
        let mut st = conn.prepare(&sql)?;
        let map_row = |r: &rusqlite::Row<'_>| {
            Ok(Agg {
                title_id: r.get(0)?,
                primary_title: r.get(1)?,
                year: r.get(2)?,
                release_count: r.get::<_, i64>(3)?.max(0) as u64,
                publisher_count: r.get::<_, i64>(4)?.max(0) as u64,
                episode_count: r.get::<_, i64>(5)?.max(0) as u64,
                total_size: r.get::<_, i64>(6)?.max(0) as u64,
                best_res: r.get(7)?,
                is_hdr: r.get::<_, i64>(8)? != 0,
            })
        };
        let limit_i = page_limit as i64;
        let skip_i = skip as i64;
        let mut aggs: Vec<Agg> = if !has_query {
            st.query_map(rusqlite::params![kind, limit_i, skip_i], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else if use_fts {
            let fq = fts_query.as_deref().unwrap_or("");
            st.query_map(rusqlite::params![kind, fq, &like_pat, limit_i, skip_i], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            st.query_map(rusqlite::params![kind, &like_pat, limit_i, skip_i], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        };

        // Bounded poster hydration (audit §6.2): keep up to 3 newest envelopes per
        // title on the CURRENT PAGE (indexed by mc_hash_fetched).
        let title_ids: Vec<String> = aggs.iter().map(|a| a.title_id.clone()).collect();
        let mut posters: std::collections::HashMap<String, String> = Default::default();
        if !title_ids.is_empty() {
            let placeholders = title_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let mut expanded = conn.prepare(&format!(
                "SELECT title_id, envelope FROM ( \
                    SELECT ce.title_id, mc.envelope, \
                           ROW_NUMBER() OVER (PARTITION BY ce.title_id ORDER BY mc.fetched_at DESC) AS rn \
                    FROM manifest_cache mc \
                    JOIN catalog_entry ce ON ce.manifest_hash = mc.manifest_hash \
                    WHERE ce.status='active' AND ce.title_id IN ({placeholders}) \
                 ) WHERE rn <= 3",
            ))?;
            let params: Vec<&dyn rusqlite::ToSql> =
                title_ids.iter().map(|t| t as &dyn rusqlite::ToSql).collect();
            let rows = expanded
                .query_map(params.as_slice(), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (tid, envelope) in rows {
                if posters.contains_key(&tid) {
                    continue;
                }
                if let Ok(m) = serde_json::from_slice::<Manifest>(&envelope) {
                    if let Some(p) = m.title.poster_url {
                        posters.insert(tid, p);
                    }
                }
            }
        }
        let rows: Vec<CatalogTitleDto> = aggs
            .drain(..)
            .map(|a| CatalogTitleDto {
                poster_url: posters.remove(&a.title_id),
                is_hdr: a.is_hdr,
                title_id: a.title_id,
                kind: kind.to_string(),
                primary_title: a.primary_title,
                year: a.year,
                release_count: a.release_count,
                publisher_count: a.publisher_count,
                episode_count: a.episode_count,
                total_size: a.total_size,
                best_resolution: (!a.best_res.is_empty()).then_some(a.best_res),
            })
            .collect();
        let total = total_matching.max(0) as usize;
        let has_more = skip.saturating_add(rows.len()) < total;
        Ok(CatalogTitlePageDto {
            rows,
            skip,
            has_more,
            total_matching: total,
        })
    }

    pub fn catalog_search(&self, q: &str) -> FfiResult<Vec<CatalogRowDto>> {
        let conn = self.conn()?;
        let rows = mv_store::search(&conn, &SearchQuery::Text(q.to_string()), 100, 0)
            .map_err(|e| FfiError::runtime("E_SEARCH", format!("{e}")))?;
        Ok(rows.into_iter().map(catalog_row_to_dto).collect())
    }

    /// A21 (B-2): title detail — reads `catalog_entry` (streambridge schema,
    /// NOT publisher-only `title` table) and hydrates synopsis/poster/backdrop/
    /// genres/duration from the cached `Manifest` JSON in `manifest_cache` when
    /// present (L8/D7: render when present, never fabricate).
    pub fn title_detail(&self, title_id: &str) -> FfiResult<TitleDetail> {
        let conn = self.conn()?;
        let (kind, primary_title, year, external_ids, release_id): (
            String,
            String,
            Option<i64>,
            Option<String>,
            String,
        ) = conn
            .query_row(
                "SELECT kind, primary_title, year, external_ids, release_id \
                 FROM catalog_entry WHERE title_id=?1 AND status='active' \
                 ORDER BY season IS NOT NULL, season, episode LIMIT 1",
                [title_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    FfiError::usage("E_NO_TITLE", format!("no title '{title_id}'"))
                }
                other => FfiError::from(other),
            })?;

        // Hydrate optional publisher-supplied metadata from manifest_cache.
        let cached_manifest: Option<Manifest> = conn
            .query_row(
                "SELECT mc.envelope FROM manifest_cache mc \
                 JOIN catalog_entry ce ON ce.manifest_hash = mc.manifest_hash \
                 WHERE ce.title_id=?1 AND ce.status='active' \
                 ORDER BY mc.fetched_at DESC LIMIT 1",
                [title_id],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .ok()
            .or_else(|| {
                conn.query_row(
                    "SELECT envelope FROM manifest_cache WHERE release_id=?1 ORDER BY fetched_at DESC LIMIT 1",
                    [&release_id],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .ok()
            })
            .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok());

        let (synopsis, poster_url, background_url, genres, duration_seconds, manifest_ext_ids) =
            match cached_manifest {
                Some(m) => {
                    // Follow-up2 audit §5 P1.3: typed list (was joined string).
                    let g = if m.title.genres.is_empty() {
                        None
                    } else {
                        Some(m.title.genres.clone())
                    };
                    let dur = m.release.duration_seconds.map(|d| d.max(0.0) as u64);
                    let ext = if m.title.external_ids.is_empty() {
                        None
                    } else {
                        serde_json::to_string(&m.title.external_ids).ok()
                    };
                    (
                        m.title.synopsis,
                        m.title.poster_url,
                        m.title.background_url,
                        g,
                        dur,
                        ext,
                    )
                }
                None => (None, None, None, None, None, None),
            };

        let mut episodes = Vec::new();
        if kind == "series" {
            let mut st = conn.prepare(
                "SELECT release_id, publisher_id, season, episode, resolution, codec, hdr, size \
                 FROM catalog_entry \
                 WHERE title_id=?1 AND status='active' AND season IS NOT NULL \
                 ORDER BY season, episode, size DESC, release_id",
            )?;
            let rows = st
                .query_map([title_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, i64>(7)?.max(0) as u64,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut grouped: std::collections::BTreeMap<(i64, i64), EpisodeDto> =
                std::collections::BTreeMap::new();
            for (rid, pub_id, s, e, res, codec, hdr, size) in rows {
                let s_num = s.unwrap_or(0);
                let e_num = e.unwrap_or(0);
                let entry = grouped.entry((s_num, e_num)).or_insert_with(|| {
                    let ep_title = conn
                        .query_row(
                            "SELECT envelope FROM manifest_cache WHERE release_id=?1 ORDER BY fetched_at DESC LIMIT 1",
                            [&rid],
                            |r| r.get::<_, Vec<u8>>(0),
                        )
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
                        .and_then(|m| m.series.and_then(|sc| sc.episode_title));
                    EpisodeDto {
                        season: s_num,
                        episode: e_num,
                        title: ep_title,
                        release_id: rid.clone(),
                        copies: Vec::new(),
                    }
                });
                entry.copies.push(EpisodeCopyDto {
                    release_id: rid,
                    publisher_id: pub_id,
                    resolution: res.filter(|v| !v.trim().is_empty()),
                    codec: codec.filter(|v| !v.trim().is_empty()),
                    hdr: hdr.filter(|v| !v.trim().is_empty()),
                    size,
                });
            }
            episodes = grouped.into_values().collect();
        }
        let streams = self.streams_for_title(title_id, &kind)?;
        Ok(TitleDetail {
            title_id: title_id.to_string(),
            kind,
            primary_title,
            year,
            synopsis,
            poster_url,
            background_url,
            external_ids: external_ids.or(manifest_ext_ids),
            genres,
            duration_seconds,
            episodes,
            streams,
        })
    }

    fn streams_for_title(&self, title_id: &str, kind: &str) -> FfiResult<Vec<StreamDto>> {
        let core = self.bridge()?;
        let rows = core.streams(kind, title_id);
        let conn = self.conn()?;
        Ok(rows
            .into_iter()
            .map(|s| {
                let release_id = s
                    .url
                    .strip_prefix("session:")
                    .unwrap_or(&s.url)
                    .to_string();
                let publisher_id: Option<String> = conn
                    .query_row(
                        "SELECT publisher_id FROM catalog_entry WHERE release_id=?1 LIMIT 1",
                        [&release_id],
                        |r| r.get(0),
                    )
                    .ok();
                StreamDto {
                    name: s.name,
                    description: s.description,
                    release_id,
                    publisher_id,
                }
            })
            .collect())
    }

    /// Mint a loopback playback URL using the active ServeHandle's actual port
    /// when running (B-20).
    pub fn stream_url(&self, kind: &str, id: &str) -> FfiResult<String> {
        let cfg = self.cfg()?;
        let active_port = self
            .serve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| h.port)
            .unwrap_or(cfg.network.port);
        let core = self.bridge()?;
        let rows = core.streams(kind, id);
        let first = rows
            .first()
            .ok_or_else(|| FfiError::usage("E_NO_STREAM", "no playable copies"))?;
        let release_id = first
            .url
            .strip_prefix("session:")
            .ok_or_else(|| FfiError::runtime("E_URL", "unexpected stream url shape"))?
            .to_string();
        let conn = self.conn()?;
        let publisher_id: String = conn
            .query_row(
                "SELECT publisher_id FROM catalog_entry WHERE release_id=?1 LIMIT 1",
                [&release_id],
                |r| r.get(0),
            )
            .map_err(|_| FfiError::usage("E_NO_STREAM", "release not in catalog"))?;
        let token = core.create_session(&publisher_id, &release_id);
        // 30.10: this mint serves the LOCAL player (Media3 → 127.0.0.1). The
        // old code used `network.advertise_host`, which in LAN mode is a
        // non-loopback IP — cleartext to it is blocked by the app's
        // network_security_config, so the legacy fallback URL could never
        // load. Stremio/LAN consumers get advertised URLs from the HTTP
        // add-on layer (mv-http router), which has its own advertise logic.
        Ok(format!("http://127.0.0.1:{}/m/{}", active_port, token))
    }

    /// Mint a playback URL for an exact active release_id (P1.1/P1.2), optionally
    /// forcing loopback `127.0.0.1` for local ExoPlayer playback regardless of LAN advertise_host.
    pub fn stream_url_for_release(&self, release_id: &str, loopback_only: bool) -> FfiResult<String> {
        let cfg = self.cfg()?;
        let active_port = self
            .serve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| h.port)
            .unwrap_or(cfg.network.port);
        let core = self.bridge()?;
        let conn = self.conn()?;
        let publisher_id: String = conn
            .query_row(
                "SELECT publisher_id FROM catalog_entry WHERE release_id=?1 AND status='active' LIMIT 1",
                [release_id],
                |r| r.get(0),
            )
            .map_err(|_| FfiError::usage("E_NO_STREAM", "release not in catalog"))?;
        let token = core.create_session(&publisher_id, release_id);
        let host = if loopback_only { "127.0.0.1" } else { cfg.network.advertise_host.as_str() };
        Ok(format!("http://{host}:{active_port}/m/{token}"))
    }

    // ---------- A22: integrity ----------

    pub fn verify_release(&self, release_id: &str) -> FfiResult<IntegrityDto> {
        let core = self.bridge()?;
        let engine = self
            .rt
            .block_on(core.engine_for(release_id))
            .map_err(|e| FfiError::runtime("E_ENGINE", e))?;
        let rep = self
            .rt
            .block_on(engine.verify_release_integrity(CancellationToken::new()))
            .map_err(|e| FfiError::runtime("E_VERIFY", format!("{e}")))?;
        Ok(IntegrityDto {
            release_id: release_id.to_string(),
            record_count: rep.record_count,
            expected_root: rep.expected_root.clone(),
            computed_root: rep.computed_root,
            root_matches: rep.root_matches,
            corrupt_records: rep.corrupt_records,
            unfetchable_records: rep.unfetchable_records,
            root_present: rep.expected_root.is_some(),
        })
    }

    // ---------- A23: cache (L9 + B-19) ----------

    pub fn cache_status(&self) -> FfiResult<CacheStatus> {
        let cfg = self.cfg()?;
        let conn = self.conn()?;
        let cache_dir = self.data_dir.join("cache");
        let used = dir_size(&cache_dir);
        let entries: i64 = conn
            .query_row("SELECT COUNT(*) FROM catalog_entry WHERE status='active'", [], |r| r.get(0))
            .unwrap_or(0);
        Ok(CacheStatus {
            disk_used_bytes: used,
            disk_quota_bytes: cfg.cache.disk_mib as u64 * 1024 * 1024,
            disk_enabled: cfg.cache.disk_enabled && cfg.cache.disk_mib > 0,
            catalog_entries: entries,
        })
    }

    /// cache clear — wipes catalog tables, encrypted disk cache dir, AND drops
    /// in-memory engine LRU + active playback sessions (B-19 / C7).
    pub fn cache_clear(&self) -> FfiResult<()> {
        let conn = self.conn()?;
        conn.execute("DELETE FROM catalog_entry", [])?;
        conn.execute("DELETE FROM catalog_fts", [])?;
        conn.execute("DELETE FROM catalog_fts_map", []).ok();
        conn.execute("DELETE FROM manifest_cache", []).ok();
        let dir = self.data_dir.join("cache");
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
            std::fs::create_dir_all(&dir)?;
        }
        // Evict in-memory engine LRU (zeroizing DEKs and record caches) and
        // sessions even if the HTTP server holds an Arc<BridgeCore>.
        let server_running = self.serve.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if let Some(core) = self.bridge.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            core.engines.lock().unwrap_or_else(|e| e.into_inner()).clear();
            core.sessions.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        if !server_running {
            *self.bridge.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        Ok(())
    }

    pub fn cache_reindex(&self) -> FfiResult<()> {
        let conn = self.conn()?;
        mv_store::fts_rebuild(&conn).map_err(|e| FfiError::runtime("E_FTS", format!("{e}")))
    }

    // ---------- A24: telemetry ----------

    pub fn telemetry(&self) -> FfiResult<TelemetryDto> {
        let core = self.bridge()?;
        let (snap, alive, seek) = core.playback_telemetry();
        let mut dto = TelemetryDto::from(snap);
        dto.engines_alive = alive;
        (dto.seek_p50_ms, dto.seek_p95_ms, dto.seek_p99_ms) = match seek {
            Some((a, b, c)) => (Some(a), Some(b), Some(c)),
            None => (None, None, None),
        };
        dto.ttfb_p50_ms = core.ttfb_p50();
        // 30.10: HTTP-layer counters + remaining Telegram cooldown — the
        // two blind spots that made the 30.9 stall undiagnosable.
        if let Ok(h) = serde_json::from_str::<serde_json::Value>(&mv_http::http_stats_snapshot().to_string()) {
            dto.http_requests = h.get("http_requests_received").and_then(|v| v.as_u64()).unwrap_or(0);
            dto.http_status_2xx = h.get("http_status_2xx").and_then(|v| v.as_u64()).unwrap_or(0);
            dto.http_status_4xx = h.get("http_status_4xx").and_then(|v| v.as_u64()).unwrap_or(0);
            dto.http_status_5xx = h.get("http_status_5xx").and_then(|v| v.as_u64()).unwrap_or(0);
            dto.http_body_errors = h.get("http_body_errors").and_then(|v| v.as_u64()).unwrap_or(0);
            dto.http_session_miss = h.get("http_session_miss").and_then(|v| v.as_u64()).unwrap_or(0);
        }
        {
            // cooldown of the shared account governor (transport-owned when
            // live; fallback to the BridgeCore governor otherwise)
            let g = core
                .transport
                .as_ref()
                .and_then(|t| t.account_governor())
                .unwrap_or_else(|| std::sync::Arc::clone(&core.read_governor));
            dto.telegram_cooldown_ms = g
                .diagnostics(mv_telegram::governor::GovernorKey {
                    dc: 0,
                    class: mv_telegram::governor::MethodClass::GetFileRead,
                })
                .cooldown_remaining_ms;
        }
        Ok(dto)
    }

    // ---------- A25: doctor (gap L5 + B-23 §R budgets table) ----------

    pub fn doctor(&self) -> FfiResult<DoctorReport> {
        let mut checks = Vec::new();
        let dek = [1u8; 32];
        let ctx = mv_crypto::ReleaseCtx::from_dek(&dek, [2u8; 12], [3u8; 16]);
        let kat = mv_crypto::encrypt_record(&ctx, 0, b"probe")
            .ok()
            .and_then(|w| mv_crypto::decrypt_record(&ctx, 0, &w).ok())
            .map(|p| p == b"probe")
            .unwrap_or(false);
        checks.push(DoctorCheck {
            name: "crypto KAT".into(),
            ok: kat,
            detail: if kat { "ok".into() } else { "FAIL".into() },
        });
        let conn = self.conn()?;
        let (sqlite_ver, fts5_opt) = crate::mvcore::sqlite_diag(&conn);
        checks.push(DoctorCheck {
            name: "sqlite engine".into(),
            ok: sqlite_ver != "unknown",
            detail: format!("sqlite={sqlite_ver}, fts5={fts5_opt}"),
        });
        let fts = mv_store::fts_self_check(&conn).unwrap_or(false);
        checks.push(DoctorCheck { name: "FTS5".into(), ok: fts, detail: if fts { "ok".into() } else { "FAIL".into() } });
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM publisher", [], |r| r.get(0)).unwrap_or(0);
        checks.push(DoctorCheck { name: "publishers".into(), ok: n > 0, detail: format!("{n}") });
        let cfg = self.cfg()?;
        let tg_ok = cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty();
        checks.push(DoctorCheck {
            name: "telegram configured".into(),
            ok: tg_ok,
            detail: if tg_ok { "configured".into() } else { "not configured".into() },
        });
        let libsql_ok = !cfg!(feature = "live-telegram") || !tg_ok || crate::libsql_initialized_first();
        checks.push(DoctorCheck {
            name: "sqlite init order (K.1)".into(),
            ok: libsql_ok,
            detail: if libsql_ok {
                if cfg!(feature = "live-telegram") { "libsql-first".into() } else { "non-live build".into() }
            } else {
                "pending restart after Telegram setup".into()
            },
        });
        let lan_note = if cfg.network.lan {
            format!(" (lan, token set={})", !cfg.network.lan_token.is_empty())
        } else {
            String::new()
        };
        checks.push(DoctorCheck {
            name: "bind address".into(),
            ok: cfg.network.bind == "127.0.0.1" || cfg.network.lan,
            detail: format!("{}:{}{}", cfg.network.bind, cfg.network.port, lan_note),
        });

        // v3.8 §R rule 3 budgets table (B-23, matches CLI streambridge doctor)
        let per_engine = (cfg.cache.memory_total_mib / cfg.playback.max_active_engines.max(1))
            .max(1)
            .min(cfg.cache.memory_mib.max(1));
        let budgets = vec![
            BudgetRowDto {
                label: "record caches (sum)".into(),
                value: format!(
                    "<= {} MiB ({} MiB x <= {} engines)",
                    per_engine * cfg.playback.max_active_engines,
                    per_engine,
                    cfg.playback.max_active_engines
                ),
            },
            BudgetRowDto {
                label: "download in-flight".into(),
                value: format!(
                    "<= {} x {} KiB / session",
                    cfg.download.workers.clamp(1, 8),
                    cfg.download.part_bytes / 1024
                ),
            },
            BudgetRowDto {
                label: "prefetch".into(),
                value: format!("<= {} record(s), 1 task / release", cfg.playback.head_prefetch_records),
            },
            BudgetRowDto {
                label: "disk cache".into(),
                value: if cfg.cache.disk_enabled && cfg.cache.disk_mib > 0 {
                    format!("{} MiB quota", cfg.cache.disk_mib)
                } else {
                    "disabled".into()
                },
            },
        ];

        Ok(DoctorReport { checks, budgets })
    }

    // ---------- Follow-up audit §6.1: typed settings contract ----------

    /// Revisioned, non-secret settings snapshot for the typed editors.
    pub fn settings_snapshot(&self) -> FfiResult<SettingsSnapshotDto> {
        let toml_text = self.config_get()?;
        let values = crate::settings_contract::snapshot_values(&toml_text)
            .map_err(|e| FfiError::config("E_CONFIG", e))?;
        Ok(SettingsSnapshotDto {
            revision: crate::settings_contract::read_revision(&self.data_dir),
            values,
        })
    }

    /// Merge a `{section.key: value}` patch (carrying its revision echo) into
    /// the config; rejects stale/missing revisions and secret keys.

    /// Follow-up2 audit P1.1/P1.2/P1.3: ONE serialized settings mutation —
    /// read → (optional secret merge) → patch merge → validate → atomic
    /// write → durable revision bump, all under the per-core settings lock.
    /// No partial saves; stale revisions are rejected.
    pub fn settings_update(&self, patch_json: &str) -> FfiResult<SettingsSnapshotDto> {
        // Follow-up2 audit §4 P1.3: the Kotlin facade sends ONE payload that
        // may carry an optional `secret {kind, value}` object — a single
        // logical, atomic save. Extract it here, never inside the patch.
        let doc: serde_json::Value = serde_json::from_str(patch_json)
            .map_err(|e| FfiError::config("E_PATCH", format!("patch parse: {e}")))?;
        let secret = doc
            .get("secret")
            .and_then(|s| s.as_object())
            .map(|o| {
                (
                    o.get("kind").and_then(|k| k.as_str()).unwrap_or("").to_string(),
                    o.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                )
            });
        match secret {
            Some((kind, value)) => {
                let stripped = serde_json::json!({
                    "revision": doc.get("revision").cloned().unwrap_or(serde_json::Value::Null),
                    "values": doc.get("values").cloned().unwrap_or_default(),
                })
                .to_string();
                self.settings_update_with_secrets(&stripped, Some((&kind, &value)))
            }
            None => self.settings_update_with_secrets(patch_json, None),
        }
    }

    pub fn settings_update_with_secrets(
        &self,
        patch_json: &str,
        secret: Option<(&str, &str)>,
    ) -> FfiResult<SettingsSnapshotDto> {
        let _guard = self.settings_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.config_get()?;
        let merged = match secret {
            Some((kind, value)) => crate::settings_contract::apply_secret_to_toml(
                &crate::settings_contract::apply_patch(&self.data_dir, &current, patch_json)
                    .map_err(|e| {
                        if e.contains("E_STALE_REVISION") {
                            FfiError::config("E_STALE_REVISION", e)
                        } else {
                            FfiError::config("E_PATCH", e)
                        }
                    })?,
                kind,
                value,
            )
            .map_err(|e| FfiError::config("E_PATCH", e))?,
            None => crate::settings_contract::apply_patch(&self.data_dir, &current, patch_json)
                .map_err(|e| {
                    if e.contains("E_STALE_REVISION") {
                        FfiError::config("E_STALE_REVISION", e)
                    } else if e.contains("E_MISSING_REVISION") {
                        FfiError::config("E_MISSING_REVISION", e)
                    } else {
                        FfiError::config("E_PATCH", e)
                    }
                })?,
        };
        let cfg: Config =
            toml::from_str(&merged).map_err(|e| FfiError::config("E_PARSE", format!("{e}")))?;
        cfg.validate().map_err(|e| FfiError::config("E_VALIDATE", e))?;
        crate::settings_contract::write_config_atomic(&self.data_dir, &merged)
            .map_err(|e| FfiError::config("E_WRITE", e))?;
        let revision = crate::settings_contract::bump_revision(&self.data_dir)
            .map_err(|e| FfiError::config("E_REVISION", e))?;
        let values = crate::settings_contract::snapshot_values(&merged)
            .map_err(|e| FfiError::config("E_CONFIG", e))?;
        Ok(SettingsSnapshotDto { revision, values })
    }

}

fn catalog_row_to_dto(r: mv_store::CatalogRow) -> CatalogRowDto {
    CatalogRowDto {
        title_id: r.title_id,
        release_id: r.release_id,
        publisher_id: r.publisher_id,
        kind: r.kind,
        primary_title: r.primary_title,
        year: r.year,
        resolution: r.resolution,
        codec: r.codec,
        hdr: r.hdr,
        size: r.size.max(0) as u64,
        season: r.season,
        episode: r.episode,
    }
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut total = 0;
    for e in rd.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            total += dir_size(&e.path());
        } else {
            total += meta.len();
        }
    }
    total
}
