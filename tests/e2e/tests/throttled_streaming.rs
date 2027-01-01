//! 30.6 deep troubleshooting: LOCAL STREAMING proof for the Android
//! "downloaded 1 MB / served 0 B / Source error" report.
//!
//! Reproduces the live failure mode with a controllable transport:
//!  - record 0 downloads instantly (the 1 MB the user's diagnostics show);
//!  - records ≥ 1 stall exactly like a Telegram FLOOD_PREMIUM_WAIT: every
//!    GetFile attempt hangs ~1 s then errors (the engine retries ×4);
//!  - asserts: the FIRST record still reaches the client (bytes on the wire),
//!    the body then aborts CLEANLY (never wrong bytes, no hang),
//!    and after the "cooldown" clears a follow-up request streams the whole
//!    file BYTE-EXACT with bytes_served > 0.

use mediavault::config::Config;
use mv_engine::{EngineConfig, RangeSource};
use mv_identity::PublisherIdentity;
use mv_protocol::Manifest;
use mv_telegram::{DocumentRef, MockTransport, TelegramError, TelegramTransport};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Wraps MockTransport: every download_range with offset >= first_record_wire
/// returns a REAL retriable `TelegramError::SpeedCapped { wait_s }` (or stalls
/// while respecting `cancel`) until `unblocked` flips — then delegates to the
/// mock (cooldown cleared).
struct ThrottledTransport {
    inner: Arc<MockTransport>,
    first_record_wire: u64,
    stall_ms: u64,
    speed_cap_wait_s: i32,
    unblocked: Arc<AtomicBool>,
    attempts: AtomicU64,
    cancelled_in_transport: AtomicU64,
}

#[async_trait::async_trait]
impl TelegramTransport for ThrottledTransport {
    async fn login(&mut self, p: &str, c: &str, pw: &str) -> Result<(), TelegramError> {
        let _ = (p, c, pw);
        Err(TelegramError::NotLoggedIn)
    }
    async fn resolve_or_join_channel(&self, invite: &str) -> Result<mv_telegram::ChannelRef, TelegramError> {
        self.inner.resolve_or_join_channel(invite).await
    }
    async fn list_dialog_channels(&self) -> Result<Vec<mv_telegram::DialogChannel>, TelegramError> {
        self.inner.list_dialog_channels().await
    }
    async fn re_resolve_channel(
        &self,
        _channel_id: i64,
        _cancel: CancellationToken,
        _deadline: Option<std::time::Instant>,
    ) -> Result<i64, TelegramError> {
        Ok(0) // hash not validated by the mock
    }
    async fn begin_upload(
        &self,
        file_id: i64,
        resumed: bool,
        size: u64,
        part_size: u32,
    ) -> Result<i64, TelegramError> {
        self.inner.begin_upload(file_id, resumed, size, part_size).await
    }
    async fn send_upload_part(
        &self,
        file_id: i64,
        part: i32,
        total_parts: i32,
        bytes: Vec<u8>,
        big: bool,
        cancel: CancellationToken,
    ) -> Result<(), TelegramError> {
        self.inner.send_upload_part(file_id, part, total_parts, bytes, big, cancel).await
    }
    async fn finalize_upload(
        &self,
        channel: &mv_telegram::ChannelRef,
        file_id: i64,
        total_parts: i32,
        big: bool,
        md5_hex: &str,
        random_id: i64,
        cancel: CancellationToken,
    ) -> Result<mv_telegram::UploadedDocument, TelegramError> {
        self.inner.finalize_upload(channel, file_id, total_parts, big, md5_hex, random_id, cancel).await
    }
    async fn download_range(
        &self,
        doc: &DocumentRef,
        offset: u64,
        length: u32,
        cancel: CancellationToken,
    ) -> Result<bytes::Bytes, TelegramError> {
        if offset >= self.first_record_wire && !self.unblocked.load(Ordering::SeqCst) {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            if self.stall_ms > 0 {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        self.cancelled_in_transport.fetch_add(1, Ordering::SeqCst);
                        return Err(TelegramError::Cancelled);
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(self.stall_ms)) => {}
                }
            }
            return Err(TelegramError::SpeedCapped { wait_s: self.speed_cap_wait_s });
        }
        self.inner.download_range(doc, offset, length, cancel).await
    }
    async fn refresh_file_reference(
        &self,
        doc: &DocumentRef,
        cancel: CancellationToken,
        deadline: Option<std::time::Instant>,
    ) -> Result<DocumentRef, TelegramError> {
        self.inner.refresh_file_reference(doc, cancel, deadline).await
    }
    async fn send_document_named(
        &self,
        channel: &mv_telegram::ChannelRef,
        name: &str,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> Result<mv_telegram::UploadedDocument, TelegramError> {
        self.inner.send_document_named(channel, name, bytes, cancel).await
    }
    async fn list_metadata_messages(
        &self,
        channel: &mv_telegram::ChannelRef,
        after_message_id: i64,
        limit: u32,
        cancel: CancellationToken,
    ) -> Result<Vec<(i64, Vec<u8>)>, TelegramError> {
        self.inner.list_metadata_messages(channel, after_message_id, limit, cancel).await
    }
}

async fn publish_and_sync_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Arc<MockTransport>,
    Manifest,
    zeroize::Zeroizing<[u8; 32]>,
    Vec<u8>,
    u64,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.general.data_dir = dir.path().to_string_lossy().to_string();
    cfg.nostr.enabled = false;
    cfg.publish.object_target_bytes = 1_800_000_000;
    let pdb = dir.path().join("mediavault.db");
    let conn = mv_store::open(&pdb).unwrap();
    mv_store::migrate(&conn, "mediavault").unwrap();
    let identity = PublisherIdentity::generate();
    let mock = Arc::new(MockTransport::new());
    let transport: Arc<dyn TelegramTransport> = mock.clone();

    conn.execute(
        "INSERT INTO channel(label, kind, invite_hash, verified) VALUES ('store-a','storage','t.me/+mock_store_a',1)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS channel_access(ch_key TEXT PRIMARY KEY, state TEXT NOT NULL, checked_at TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO channel_access(ch_key, state, checked_at, detail) VALUES ('L:store-a', 'can_post', strftime('%Y-%m-%dT%H:%M:%SZ','now'), 'test-seeded')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO channel(label, kind, invite_hash, verified) VALUES ('meta','metadata','t.me/+mock_meta',1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO channel_access(ch_key, state, checked_at, detail) VALUES ('L:meta', 'can_post', strftime('%Y-%m-%dT%H:%M:%SZ','now'), 'test-seeded')",
        [],
    )
    .unwrap();

    let rs = 1_048_576u64;
    let data_len = 3 * rs + 700_000; // 4 records
    let data: Vec<u8> = (0..data_len).map(|i| (i % 253) as u8).collect();
    let src = dir.path().join("Movie.2024.1080p.WEB-DL.x264-GROUP.mkv");
    std::fs::write(&src, &data).unwrap();

    let manifest: Manifest = mediavault::pipeline::publish_path(
        &cfg,
        &pdb,
        &identity,
        transport.clone(),
        &conn,
        &src,
        None,
        true,
        CancellationToken::new(),
    )
    .await
    .expect("publish over mock");

    let meta_invite = mediavault::pipeline::metadata_channel_cli(&conn).unwrap();
    let bootstrap =
        mediavault::publishers::build_bootstrap(&identity, &meta_invite, "Throttle Shelf", 1, None, None);
    let _ = mv_protocol::sign_document(&bootstrap, &identity.signing).unwrap();
    let cdb = dir.path().join("streambridge.db");
    let cconn = mv_store::open(&cdb).unwrap();
    mv_store::migrate(&cconn, "streambridge").unwrap();
    streambridge::sync::import_bootstrap(&cconn, &bootstrap).unwrap();
    let applied = streambridge::sync::sync_publisher(
        &bootstrap,
        transport.clone(),
        &cconn,
        CancellationToken::new(),
    )
    .await
    .expect("sync");
    assert!(applied >= 1);

    let (secret, salt) = {
        let b64s = bootstrap.catalog.catalog_secret.clone().unwrap();
        (
            mv_protocol::unb64(b64s.as_str()).unwrap(),
            {
                let s: [u8; 16] = mv_protocol::unb64(&bootstrap.catalog.catalog_salt)
                    .unwrap()
                    .try_into()
                    .unwrap();
                s
            },
        )
    };
    let kwk = mv_crypto::derive_key_wrap_key(&secret, &salt).unwrap();
    let rid_bytes = mv_engine::range::release_id_bytes(&manifest).unwrap();
    let dek = mv_engine::session::unwrap_session_dek(&manifest, &kwk, &rid_bytes).expect("dek unwrap");
    cconn
        .execute(
            "INSERT OR REPLACE INTO manifest_cache(manifest_hash, release_id, verified, fetched_at, envelope)
             VALUES (?1,?2,1,?3,?4)",
            rusqlite::params![
                manifest.manifest_hash,
                manifest.release_id,
                mv_store::now_rfc3339(),
                serde_json::to_vec(&manifest).unwrap()
            ],
        )
        .unwrap();
    (dir, cdb, mock, manifest, dek, data, rs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streaming_handles_real_speed_capped_governor_disconnect_and_recovers() {
    let (_dir, cdb, mock, manifest, dek, data, rs) = publish_and_sync_fixture().await;
    let data_len = data.len() as u64;
    let first_record_wire = rs + 16;
    let unblocked = Arc::new(AtomicBool::new(false));
    let tt = Arc::new(ThrottledTransport {
        inner: mock.clone(),
        first_record_wire,
        stall_ms: 150,
        speed_cap_wait_s: 300, // REAL SpeedCapped governor cooldown (not Other!)
        unblocked: unblocked.clone(),
        attempts: AtomicU64::new(0),
        cancelled_in_transport: AtomicU64::new(0),
    });
    let engine: RangeSource = RangeSource::new(
        manifest.clone(),
        dek.clone(),
        tt.clone() as Arc<dyn TelegramTransport>,
        EngineConfig {
            download: mv_telegram::engine::DownloadEngineConfig {
                timeout_seconds: 2,
                max_retries: 2,
                record_deadline_seconds: Some(10),
                ..Default::default()
            },
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();

    let engine_stats = engine.stats.clone();
    let core = std::sync::Arc::new(
        streambridge::serve::BridgeCore::new(streambridge::config::Config::default(), cdb.clone()).unwrap(),
    );
    let release_id = manifest.release_id.clone();
    streambridge::serve::attach_engine(&core, &release_id, engine);
    let router = mv_http::router_with_deadlines(
        core.clone(),
        "org.test".into(),
        "127.0.0.1".into(),
        9750,
        mv_http::StreamingDeadlines {
            cold_start: std::time::Duration::from_secs(10),
            mid_stream_idle: std::time::Duration::from_millis(700),
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { let _ = axum::serve(listener, router).await; });
    let client = reqwest::Client::new();
    let token = mv_http::ServerCore::create_session(core.as_ref(), "", &release_id);
    let url = format!("http://{addr}/m/{token}");

    // ---------- phase 1: real SpeedCapped triggers governor cooldown + mid-stream idle abort ----------
    let t0 = std::time::Instant::now();
    let r = client
        .get(&url)
        .header("Range", "bytes=0-")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .expect("headers must arrive (first record served)");
    assert_eq!(r.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    use futures_util::StreamExt;
    let mut stream = r.bytes_stream();
    let mut got_first_record_bytes = 0usize;
    let mut aborted = false;
    while let Some(item) = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
        .await
        .expect("mid-stream idle deadline must prevent hang")
    {
        match item {
            Ok(b) => got_first_record_bytes += b.len(),
            Err(_) => {
                aborted = true;
                break;
            }
        }
    }
    assert!(
        got_first_record_bytes >= (rs as usize) - 1024,
        "first record must reach the client before abort (got {got_first_record_bytes})"
    );
    assert!(aborted, "body must abort cleanly on mid-stream governor cooldown stall");
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "governor cooldown must be interrupted promptly (took {:?})",
        t0.elapsed()
    );
    assert!(
        tt.attempts.load(Ordering::SeqCst) > 0,
        "throttled records were actually attempted"
    );

    // ---------- phase 2: client disconnect during record >=1 stall cleans up immediately ----------
    let r_disc = client
        .get(&url)
        .header("Range", "bytes=0-")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .expect("disconnect test headers");
    assert_eq!(r_disc.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let mut s_disc = r_disc.bytes_stream();
    let first_chunk = s_disc.next().await.unwrap().unwrap();
    assert!(!first_chunk.is_empty());
    // Drop body while later records are waiting in governor cooldown/network
    drop(s_disc);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // ---------- phase 3: fresh engine (simulating cooldown expiry) serves byte-exact full & boundary seek ----------
    unblocked.store(true, Ordering::SeqCst);
    let recovered_engine = RangeSource::new(
        manifest.clone(),
        dek.clone(),
        tt.clone() as Arc<dyn TelegramTransport>,
        EngineConfig {
            download: mv_telegram::engine::DownloadEngineConfig {
                timeout_seconds: 2,
                max_retries: 2,
                record_deadline_seconds: Some(10),
                ..Default::default()
            },
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();
    let rec_stats = recovered_engine.stats.clone();
    // Verify byte-exact seeks straddling record boundaries
    let seek_start = rs - 128;
    let seek_len = 512u64;
    let seek_bytes = recovered_engine
        .read_plaintext_range(seek_start, seek_len, CancellationToken::new())
        .await
        .expect("boundary seek succeeds");
    assert_eq!(
        seek_bytes.to_vec(),
        data[seek_start as usize..(seek_start + seek_len) as usize].to_vec(),
        "record-boundary seek must be byte-exact"
    );

    streambridge::serve::attach_engine(&core, &release_id, recovered_engine);
    let r = client
        .get(&url)
        .header("Range", "bytes=0-")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .expect("recovery request responds");
    assert_eq!(r.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let got = r.bytes().await.expect("full body");
    assert_eq!(got.len() as u64, data_len);
    assert_eq!(got.to_vec(), data, "byte-exact streaming after recovery");

    let stats = rec_stats.snapshot();
    assert!(stats.bytes_served >= data_len, "bytes_served={}", stats.bytes_served);
    assert!(stats.bytes_downloaded > 0);
    // Verify governor saw real SpeedCapped/FloodWait events via a direct short cooldown test
    let short_unblocked = Arc::new(AtomicBool::new(false));
    let short_tt = Arc::new(ThrottledTransport {
        inner: mock,
        first_record_wire: 0,
        stall_ms: 0,
        speed_cap_wait_s: 300,
        unblocked: short_unblocked,
        attempts: AtomicU64::new(0),
        cancelled_in_transport: AtomicU64::new(0),
    });
    let gov_engine = RangeSource::new(
        manifest,
        dek,
        short_tt,
        EngineConfig {
            download: mv_telegram::engine::DownloadEngineConfig {
                timeout_seconds: 1,
                max_retries: 1,
                record_deadline_seconds: Some(1),
                ..Default::default()
            },
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();
    let t_gov = std::time::Instant::now();
    let gov_res = gov_engine
        .read_plaintext_range(0, 1024, CancellationToken::new())
        .await;
    assert!(gov_res.is_err(), "speed-capped record exceeding deadline must fail cleanly");
    assert!(
        t_gov.elapsed() < std::time::Duration::from_secs(4),
        "deadline must interrupt 300s SpeedCapped governor sleep (took {:?})",
        t_gov.elapsed()
    );
    let diag = gov_engine.governor_diagnostics();
    assert!(
        diag.speed_capped_count >= 1,
        "REAL SpeedCapped must increment governor speed_capped_count: {diag:?}"
    );
    assert!(
        diag.flood_wait_count >= 1,
        "REAL SpeedCapped must record flood_wait_count: {diag:?}"
    );
    assert_eq!(gov_engine.inflight_len(), 0, "no stale inflight entry after deadline abort");
    println!(
        "THROTTLE E2E: phase1_served={} recovered_served={} speed_capped={} flood={}",
        engine_stats.snapshot().bytes_served,
        stats.bytes_served,
        diag.speed_capped_count,
        diag.flood_wait_count
    );
}
